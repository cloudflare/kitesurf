// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Additional hit-test, caret, inline geometry, transform, scroll, and sticky queries.

use smallvec::SmallVec;
use wave_dom::NodeId;

use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LineBox, LineItem};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::query::{
    collect_stacking_order, fragment_to_viewport, mat_apply, mat_invert, origin,
    point_in_clipping_ancestors, raw_fragment_to_viewport, rect, rect_contains,
    sticky_fragment_for_node, sticky_offset, transform_local_rect, union_rects, HitTestResult,
    Places, Run, RunText, ScrollState, StackingWalk, IDENTITY,
};
use crate::FragmentId;

pub(crate) fn walk_fragments(tree: &FragmentTree, visit: &mut impl FnMut(FragmentId, &Fragment)) {
    let Some(root) = tree.root() else {
        return;
    };
    let mut stack: SmallVec<[FragmentId; 32]> = SmallVec::new();
    let mut children: SmallVec<[FragmentId; 8]> = SmallVec::new();
    stack.push(root);
    while let Some(id) = stack.pop() {
        #[cfg(test)]
        crate::lookup_steps::record();
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        visit(id, fragment);
        children.clear();
        let mut child = fragment.first_child;
        while let Some(child_id) = child {
            children.push(child_id);
            child = tree.get(child_id).and_then(|node| node.next_sibling);
        }
        stack.extend(children.iter().rev().copied());
    }
}

/// The fragments whose lines hold `node`. Layout registers each text run and decoration there, so
/// a node it does not know has no lines at all, and searching the tree for some finds nothing.
pub fn fragments_with_lines_for(tree: &FragmentTree, node: NodeId) -> SmallVec<[FragmentId; 2]> {
    let has_lines = |id: &FragmentId| tree.get(*id).is_some_and(|f| !tree.lines_for(f).is_empty());
    let registered = tree.inline_fragments_for_node(node).filter(has_lines);
    let mut found: SmallVec<[FragmentId; 2]> = registered.collect();
    if found.is_empty() {
        let own = tree.fragments_for_node(node).iter();
        found.extend(own.copied().find_map(|id| line_holder_of_box(tree, id)));
    }
    found
}

/// The fragment whose lines place the inline-level box `id`. Layout does not register such a box
/// with its lines, because its parent already leads to them.
fn line_holder_of_box(tree: &FragmentTree, id: FragmentId) -> Option<FragmentId> {
    let holder = tree.text_fragment(tree.get(id)?.parent?)?;
    let has_lines = !tree.lines_for(tree.get(holder)?).is_empty();
    has_lines.then_some(holder)
}

fn inline_hit_at(
    tree: &FragmentTree,
    frag_id: FragmentId,
    fragment: &Fragment,
    point: PhysicalPoint,
) -> Option<HitTestResult> {
    let mut text_hit = None;
    let mut box_hit = None;
    for line in tree.lines_for(fragment) {
        for item in tree.line_items(line) {
            match item {
                LineItem::TextRun {
                    node_id: Some(node_id),
                    x,
                    y,
                    width,
                    ..
                } if rect_contains(rect(*x, *y, *width, line.rect.height), point) => {
                    text_hit = Some(HitTestResult {
                        fragment_id: frag_id,
                        node_id: Some(*node_id),
                    });
                }
                LineItem::InlineBoxDecoration {
                    node_id: Some(node_id),
                    rect: local,
                    ..
                } if rect_contains(*local, point) => {
                    box_hit = Some(HitTestResult {
                        fragment_id: frag_id,
                        node_id: Some(*node_id),
                    });
                }
                LineItem::AtomicBox { fragment_id, x, y } => {
                    let Some(child) = tree.get(*fragment_id) else {
                        continue;
                    };
                    let child_rect =
                        rect(*x, *y, child.border_rect.width, child.border_rect.height);
                    if rect_contains(child_rect, point)
                        && !child.visibility_hidden()
                        && !child.pointer_events_none()
                        && tree.transform(*fragment_id).is_none()
                    {
                        box_hit = Some(HitTestResult {
                            fragment_id: *fragment_id,
                            node_id: child.node_id,
                        });
                    }
                }
                _ => {}
            }
        }
    }
    text_hit.or(box_hit)
}

fn hits_in_fragment(
    tree: &FragmentTree,
    frag_id: FragmentId,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> Option<(Option<HitTestResult>, HitTestResult)> {
    let fragment = tree.get(frag_id)?;
    if fragment.visibility_hidden() || fragment.pointer_events_none() {
        return None;
    }
    let matrix = fragment_to_viewport(tree, frag_id, Some(scroll))?;
    let inv = mat_invert(matrix)?;
    let (lx, ly) = mat_apply(inv, hit_point.x, hit_point.y);
    let local_point = crate::query::point(lx, ly);
    let own = crate::query::own_line_scroll(tree, frag_id, scroll);
    let line_point = crate::query::point(lx + own.x, ly + own.y);
    let local = rect(
        0.0,
        0.0,
        fragment.border_rect.width,
        fragment.border_rect.height,
    );
    if !rect_contains(local, local_point)
        || !point_in_clipping_ancestors(tree, frag_id, hit_point, scroll)
    {
        return None;
    }
    let base = HitTestResult {
        fragment_id: frag_id,
        node_id: tree.hit_node(frag_id),
    };
    let inline = if fragment.skips_contents() {
        None
    } else {
        inline_hit_at(tree, frag_id, fragment, line_point).filter(|hit| *hit != base)
    };
    Some((inline, base))
}

/// Where the content of a fragment starts in the viewport, summed on the way down. It only has to
/// tell which fragments are nowhere near a point, and `hits_in_fragment` decides about the rest.
#[derive(Clone, Copy, Default)]
struct HitOffset {
    /// `None` below a transform, where every fragment stays a candidate.
    scrolled: Option<(f64, f64)>,
    /// The same without any scrolling, for fixed fragments further down.
    unscrolled: (f64, f64),
}

struct HitWalk<'a> {
    tree: &'a FragmentTree,
    boxes: Option<&'a crate::box_tree::BoxTree>,
    scroll: &'a ScrollState,
    point: (f64, f64),
}

impl HitWalk<'_> {
    /// How far a sum in `f32` from the fragment up may be from the one in `f64` from the root down.
    const SLACK: f64 = 8.0;

    /// Whether the point can be in `fragment`, and the offset of its content.
    fn enter(&self, id: FragmentId, fragment: &Fragment, parent: HitOffset) -> (bool, HitOffset) {
        let base = if fragment.is_fixed_position() {
            parent.scrolled.map(|_| parent.unscrolled)
        } else {
            parent.scrolled
        };
        let is_root = self.tree.root() == Some(id);
        let sticky = crate::query::own_sticky_shift(self.tree, id, fragment, self.scroll);
        let anchor = crate::query::anchor_scroll_shift(self.tree, id, self.scroll);
        let border = fragment.border_rect;
        let dx = f64::from(border.x) + f64::from(sticky.x) + f64::from(anchor.x);
        let dy = f64::from(border.y) + f64::from(sticky.y) + f64::from(anchor.y);
        let unscrolled = (parent.unscrolled.0 + dx, parent.unscrolled.1 + dy);
        let Some((x, y)) = base.filter(|_| self.tree.transform(id).is_none()) else {
            let offset = HitOffset {
                scrolled: None,
                unscrolled,
            };
            return (true, offset);
        };
        let (x, y) = (x + dx, y + dy);
        let near = |at: f64, start: f64, size: f32| {
            at >= start - Self::SLACK && at <= start + f64::from(size) + Self::SLACK
        };
        let is_near = near(self.point.0, x, border.width) && near(self.point.1, y, border.height);
        let scroll = if is_root || fragment.clips_overflow() {
            self.scroll.get(id)
        } else {
            PhysicalPoint::default()
        };
        let scrolled = Some((x - f64::from(scroll.x), y - f64::from(scroll.y)));
        let is_finite = x.is_finite() && y.is_finite();
        (
            is_root || is_near || !is_finite,
            HitOffset {
                scrolled,
                unscrolled,
            },
        )
    }
}

/// Whether the point can be in a stacking context's box, and the offset of its content.
#[derive(Clone, Copy, Default)]
struct HitContext {
    is_near: bool,
    offset: HitOffset,
}

impl StackingWalk for HitWalk<'_> {
    type Context = HitContext;
    fn emit_root(&self, context: HitContext) -> bool {
        context.is_near
    }
    fn for_children(
        &self,
        tree: &FragmentTree,
        parent: FragmentId,
        context: HitContext,
        visit: &mut impl FnMut(FragmentId),
    ) {
        if tree.get(parent).is_none_or(|owner| owner.skips_contents()) {
            return;
        }
        if let Some((_, oy)) = context.offset.scrolled {
            let local = self.point.1 - oy;
            if let Some(index) = tree.child_index().get(parent) {
                let mut children: SmallVec<[FragmentId; 8]> = SmallVec::new();
                index.visit_rev(local as f32 - 8.0, local as f32 + 8.0, |id| {
                    children.push(id)
                });
                for child in children.iter().rev() {
                    visit(*child);
                }
                return;
            }
        }
        for child in tree.children(parent) {
            visit(child);
        }
    }
    fn enter_child(
        &self,
        context: HitContext,
        child: FragmentId,
        fragment: &Fragment,
    ) -> (HitContext, bool) {
        let (is_near, offset) = self.enter(child, fragment, context.offset);
        (HitContext { is_near, offset }, is_near)
    }
    // A generated box can be laid out under a different ancestor. Its source order is still
    // right after its own element, or a tie would put the element's box on top of it.
    fn order(&self, counter: usize, child: FragmentId, fragment: &Fragment) -> usize {
        self.tree
            .hit_node(child)
            .map(|node| node.index() as usize * 2)
            .or_else(|| {
                let origin = self.boxes?.pseudo_origin(fragment.box_id)?;
                Some(origin.index() as usize * 2 + 1)
            })
            .unwrap_or((u32::MAX as usize).saturating_add(counter))
    }
    fn splits_flow(&self, fragment: &Fragment) -> bool {
        fragment.is_float() || fragment.is_inline_level()
    }
}

pub(crate) fn hit_candidates<'a>(
    tree: &'a FragmentTree,
    boxes: Option<&'a crate::box_tree::BoxTree>,
    hit_point: PhysicalPoint,
    scroll: &'a ScrollState,
) -> impl Iterator<Item = HitTestResult> + 'a {
    let mut order = Vec::with_capacity(32);
    let root = tree.root().and_then(|id| Some((id, tree.get(id)?)));
    if let Some((id, fragment)) = root {
        let walk = HitWalk {
            tree,
            boxes,
            scroll,
            point: (f64::from(hit_point.x), f64::from(hit_point.y)),
        };
        let start = HitOffset {
            scrolled: Some((0.0, 0.0)),
            unscrolled: (0.0, 0.0),
        };
        let (is_near, offset) = walk.enter(id, fragment, start);
        let context = HitContext { is_near, offset };
        collect_stacking_order(tree, &walk, id, context, &mut order);
    }
    order
        .into_iter()
        .rev()
        .filter_map(move |id| hits_in_fragment(tree, id, hit_point, scroll))
        .flat_map(|(inline, base)| inline.into_iter().chain([base]))
}

pub(crate) fn has_vertical_lines(tree: &FragmentTree, fragment: &Fragment) -> bool {
    let lines = tree.lines_for(fragment).iter();
    let mut items = lines.flat_map(|line| tree.line_items(line));
    let first = items.find_map(|item| match item {
        LineItem::TextRun { is_vertical, .. } => Some(*is_vertical),
        _ => None,
    });
    first == Some(true)
}

/// The runs of text nodes on a line. A `<br>` leaves an empty run at the end of its line too, but
/// it has no offsets, so a caret has to stay in the text beside it.
pub(crate) fn text_runs<'a>(
    tree: &'a FragmentTree,
    doc: &'a wave_dom::Document,
    line: &LineBox,
) -> impl Iterator<Item = (NodeId, Run<'a>)> + 'a {
    tree.line_items(line).iter().filter_map(move |item| {
        let LineItem::TextRun {
            node_id: Some(node),
            ..
        } = item
        else {
            return None;
        };
        doc.text(*node)?;
        Some((*node, Run::new(tree.glyphs(), item)?))
    })
}

/// The caret on a line that is nearest to a place along it, and how far that is from its text.
/// Where the direction of the text changes, the run that the place is in decides.
pub(crate) fn caret_on_line(
    tree: &FragmentTree,
    doc: &wave_dom::Document,
    line: &LineBox,
    is_vertical: bool,
    along: f32,
) -> Option<(f32, (NodeId, usize))> {
    let place = |run: &Run<'_>| along - if is_vertical { run.y } else { run.x };
    let distance = |run: &Run<'_>| run.distance_to(place(run));
    let runs = text_runs(tree, doc, line);
    let (node, run) = runs.min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))?;
    let text = RunText::of_node(doc, node)?;
    let caret = text.caret_offset(run.caret_near(text.text(), place(&run)).first);
    Some((distance(&run), (node, caret)))
}

/// A caret in `fragment`, and how far away the point is along the line. A point in its box counts
/// as on the nearest line. Others need a line at their height, as boxes side by side have.
fn caret_in_fragment(
    tree: &FragmentTree,
    doc: &wave_dom::Document,
    fragment: &Fragment,
    lx: f32,
    ly: f32,
    own: PhysicalPoint,
) -> Option<(f32, (NodeId, usize))> {
    let is_vertical = has_vertical_lines(tree, fragment);
    let (width, height) = (fragment.border_rect.width, fragment.border_rect.height);
    let is_inside = rect_contains(rect(0.0, 0.0, width, height), crate::query::point(lx, ly));
    let (box_along, box_length) = if is_vertical {
        (ly, height)
    } else {
        (lx, width)
    };
    let (lx, ly) = (lx + own.x, ly + own.y);
    let (along, across) = if is_vertical { (ly, lx) } else { (lx, ly) };
    let rows = |line: &LineBox| {
        let rect = line.rect;
        if is_vertical {
            rect.x..rect.x + rect.width
        } else {
            rect.y..rect.y + rect.height
        }
    };
    let gap = |line: &LineBox| (rows(line).start - across).max(across - rows(line).end);
    let lines = tree.lines_for(fragment);
    let line = lines.iter().find(|line| rows(line).contains(&across));
    let line = line.or_else(|| {
        let nearest = lines.iter().min_by(|a, b| gap(a).total_cmp(&gap(b)));
        nearest.filter(|_| is_inside)
    })?;
    let (from_text, caret) = caret_on_line(tree, doc, line, is_vertical, along)?;
    let from_box = (box_along - box_along.clamp(0.0, box_length.max(0.0))).abs();
    Some((from_text.min(from_box), caret))
}

fn caret_in_letter_beside(
    tree: &FragmentTree,
    doc: &wave_dom::Document,
    fragment: &Fragment,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> Option<(NodeId, usize)> {
    let id = tree.floated_letter_beside(fragment)?;
    let letter = tree.get(id)?;
    let inv = mat_invert(fragment_to_viewport(tree, id, Some(scroll))?)?;
    let (x, y) = mat_apply(inv, hit_point.x, hit_point.y);
    let bounds = rect(
        0.0,
        0.0,
        letter.border_rect.width,
        letter.border_rect.height,
    );
    if !rect_contains(bounds, crate::query::point(x, y)) {
        return None;
    }
    let (_, caret) = caret_in_fragment(tree, doc, letter, x, y, PhysicalPoint::default())?;
    Some(caret)
}

/// Locate the text node and UTF-16 caret offset under a viewport point.
pub(crate) fn caret_from_point(
    tree: &FragmentTree,
    doc: &wave_dom::Document,
    places: &Places,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> Option<(NodeId, usize)> {
    let mut nearest: Option<(f32, (NodeId, usize))> = None;
    for frag_id in places.at_row(tree, scroll, hit_point.y) {
        let Some(fragment) = tree.get(frag_id) else {
            continue;
        };
        if fragment.visibility_hidden() || fragment.pointer_events_none() {
            continue;
        }
        if tree.lines_for(fragment).is_empty() {
            continue;
        }
        if !point_in_clipping_ancestors(tree, frag_id, hit_point, scroll) {
            continue;
        }
        let Some(matrix) = fragment_to_viewport(tree, frag_id, Some(scroll)) else {
            continue;
        };
        let Some(inv) = mat_invert(matrix) else {
            continue;
        };
        let (lx, ly) = mat_apply(inv, hit_point.x, hit_point.y);
        let own = crate::query::own_line_scroll(tree, frag_id, scroll);
        let Some((away, caret)) = caret_in_fragment(tree, doc, fragment, lx, ly, own) else {
            continue;
        };
        if nearest.is_some_and(|(least, _)| least <= away) {
            continue;
        }
        let in_letter = caret_in_letter_beside(tree, doc, fragment, hit_point, scroll);
        nearest = Some((away, in_letter.unwrap_or(caret)));
        if away == 0.0 {
            break;
        }
    }
    nearest.map(|(_, caret)| caret)
}

fn text_run_rects_for_line(
    tree: &FragmentTree,
    node: NodeId,
    line: &LineBox,
    matrix: [f32; 6],
    out: &mut Vec<PhysicalRect>,
) {
    for item in tree.line_items(line) {
        if let LineItem::TextRun {
            node_id: Some(nid),
            x,
            y,
            width,
            ..
        } = item
        {
            if *nid == node {
                let local = rect(*x, *y, *width, line.rect.height);
                out.push(transform_local_rect(matrix, local));
            }
        }
    }
}

/// Union of the viewport-space text run rects belonging to one text node.
pub fn text_node_rect(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> Option<PhysicalRect> {
    let mut rects = Vec::new();
    for frag_id in fragments_with_lines_for(tree, node) {
        let Some(fragment) = tree.get(frag_id) else {
            continue;
        };
        let Some(matrix) = crate::query::lines_to_viewport(tree, frag_id, scroll) else {
            continue;
        };
        for line in tree.lines_for(fragment) {
            text_run_rects_for_line(tree, node, line, matrix, &mut rects);
        }
    }
    union_rects(rects.into_iter())
}

fn union_optional(current: Option<PhysicalRect>, next: PhysicalRect) -> Option<PhysicalRect> {
    union_rects(current.into_iter().chain([next]))
}

fn inline_line_rect(tree: &FragmentTree, node: NodeId, line: &LineBox) -> Option<PhysicalRect> {
    let items = tree.line_items(line);
    let mut bounds = None;
    let mut decorations: SmallVec<[(f32, f32); 4]> = SmallVec::new();
    for item in items {
        match item {
            LineItem::TextRun {
                node_id: Some(nid),
                x,
                y,
                width,
                ..
            } if *nid == node => {
                bounds = union_optional(bounds, rect(*x, *y, *width, line.rect.height));
            }
            LineItem::InlineBoxDecoration {
                node_id: Some(nid),
                rect: local,
                ..
            } if *nid == node => {
                bounds = union_optional(bounds, *local);
                decorations.push((local.x, local.x + local.width));
            }
            LineItem::AtomicBox { fragment_id, x, y }
                if tree.get(*fragment_id).and_then(|f| f.node_id) == Some(node) =>
            {
                let (width, height) = tree
                    .get(*fragment_id)
                    .map_or((0.0, 0.0), |f| (f.border_rect.width, f.border_rect.height));
                bounds = union_optional(bounds, rect(*x, *y, width, height));
            }
            _ => {}
        }
    }
    for item in items {
        let LineItem::TextRun {
            node_id: Some(nid),
            x,
            y,
            width,
            ..
        } = item
        else {
            continue;
        };
        if *nid == node {
            continue;
        }
        let overlaps = decorations
            .iter()
            .any(|(dx0, dx1)| *x < *dx1 && *x + *width > *dx0);
        if overlaps {
            bounds = union_optional(bounds, rect(*x, *y, *width, line.rect.height));
        }
    }
    bounds
}

/// Per-line viewport-space rects for an inline span's boxes and descendant text.
pub fn inline_line_rects(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> Vec<PhysicalRect> {
    let mut out = Vec::new();
    for frag_id in fragments_with_lines_for(tree, node) {
        let Some(fragment) = tree.get(frag_id) else {
            continue;
        };
        let Some(matrix) = crate::query::lines_to_viewport(tree, frag_id, scroll) else {
            continue;
        };
        for line in tree.lines_for(fragment) {
            if let Some(local) = inline_line_rect(tree, node, line) {
                out.push(transform_local_rect(matrix, local));
            }
        }
    }
    if out.is_empty() {
        return crate::query::client_rects(tree, node, scroll);
    }
    out
}

/// ResizeObserver boxes `[content_w, content_h, border_w, border_h]`, untransformed.
pub fn resize_observer_boxes(tree: &FragmentTree, node: NodeId) -> Option<[f32; 4]> {
    // A stand-in stands for lines that are gone, not for a box: a non-replaced inline has none.
    let mut own = tree.fragments_for_node(node).iter().copied();
    let frag_id = own.find(|&id| tree.stand_in_owner(id).is_none())?;
    let fragment = tree.get(frag_id)?;
    let border = fragment.border(tree);
    let padding = fragment.padding(tree);
    let border_w = fragment.border_rect.width;
    let border_h = fragment.border_rect.height;
    let content_w = (border_w - border.left - border.right - padding.left - padding.right).max(0.0);
    let content_h = (border_h - border.top - border.bottom - padding.top - padding.bottom).max(0.0);
    Some([content_w, content_h, border_w, border_h])
}

/// Composed 2D affine transform from the fragment root to `frag_id`.
pub fn composed_transform(tree: &FragmentTree, frag_id: FragmentId) -> [f32; 6] {
    raw_fragment_to_viewport(tree, frag_id, None).unwrap_or(IDENTITY)
}

/// Affine transform from the border box of `frag_id` to the viewport, with the offsets of the
/// scrollers and sticky boxes around it.
pub fn viewport_transform(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> [f32; 6] {
    fragment_to_viewport(tree, frag_id, Some(scroll)).unwrap_or(IDENTITY)
}

/// Unscrolled document-space origin of a fragment.
pub fn doc_position(tree: &FragmentTree, frag_id: FragmentId) -> Option<PhysicalPoint> {
    origin(tree, frag_id, None)
}

pub fn scroll_excess_from_metrics(
    tree: &FragmentTree,
    node: NodeId,
    metrics: crate::query::ScrollMetrics,
) -> Option<(f32, f32)> {
    let frag_id = tree.fragments_for_node(node).first().copied()?;
    let fragment = tree.get(frag_id)?;
    let border = fragment.border(tree);
    let (raw_w, raw_h) = if border.right > 0.0 || border.bottom > 0.0 {
        child_overflow_extent(tree, frag_id)
    } else {
        (0.0, 0.0)
    };
    let border_w = fragment.border_rect.width;
    let border_h = fragment.border_rect.height;
    Some((
        axis_overflow_excess(metrics.scroll_width, border_w, border.right, raw_w),
        axis_overflow_excess(metrics.scroll_height, border_h, border.bottom, raw_h),
    ))
}

fn axis_overflow_excess(extent: f32, border_box: f32, border_end: f32, raw: f32) -> f32 {
    if extent > border_box {
        return (extent - border_box + border_end).max(0.0);
    }
    if border_end > 0.0 && raw >= border_box - 0.01 {
        return border_end;
    }
    0.0
}

fn child_overflow_extent(tree: &FragmentTree, frag_id: FragmentId) -> (f32, f32) {
    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;
    for child in tree.children(frag_id) {
        let Some(child_fragment) = tree.get(child) else {
            continue;
        };
        if child_fragment.is_fixed_position() {
            continue;
        }
        let scroll = child_fragment.scroll_overflow(tree);
        let content_w = if child_fragment.clips_overflow() {
            child_fragment.border_rect.width
        } else {
            scroll.width
        };
        let content_h = if child_fragment.clips_overflow() {
            child_fragment.border_rect.height
        } else {
            scroll.height
        };
        let margin = child_fragment.margin(tree);
        let rect = child_fragment.border_rect;
        max_x = max_x
            .max(rect.x + content_w)
            .max(rect.x + rect.width + margin.right);
        max_y = max_y
            .max(rect.y + content_h)
            .max(rect.y + rect.height + margin.bottom);
    }
    (max_x, max_y)
}

/// Every sticky fragment and its DOM node id.
pub fn sticky_nodes(tree: &FragmentTree) -> Vec<(FragmentId, Option<NodeId>)> {
    // A sticky payload always indexes a pushed constraint, so no constraint means no stickies.
    if tree.sticky(0).is_none() {
        return Vec::new();
    }
    let mut out: SmallVec<[(FragmentId, Option<NodeId>); 4]> = SmallVec::new();
    walk_fragments(tree, &mut |id, fragment| {
        if matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
            out.push((id, fragment.node_id));
        }
    });
    out.into_vec()
}

/// Sticky pin shift for a node under the current scroll state.
pub fn sticky_shift_for_node(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> PhysicalPoint {
    sticky_fragment_for_node(tree, node)
        .and_then(|id| sticky_offset(tree, id, scroll))
        .unwrap_or_default()
}

/// Resolved sticky insets `[top, right, bottom, left]` for a node.
pub fn sticky_resolved_insets(tree: &FragmentTree, node: NodeId) -> Option<[Option<f32>; 4]> {
    let frag_id = sticky_fragment_for_node(tree, node)?;
    let fragment = tree.get(frag_id)?;
    let FragmentPayload::Sticky(index) = fragment.payload() else {
        return None;
    };
    let constraint = tree.sticky(index)?;
    Some([
        constraint.top,
        constraint.right,
        constraint.bottom,
        constraint.left,
    ])
}

fn push_fragment_y_ranges(
    tree: &FragmentTree,
    id: FragmentId,
    fragment: &Fragment,
    out: &mut Vec<(NodeId, f32, f32)>,
) {
    let Some(node) = fragment.node_id else {
        return;
    };
    let Some(pos) = doc_position(tree, id) else {
        return;
    };
    let height = fragment.border_rect.height;
    if !pos.y.is_finite() || !height.is_finite() || height <= 0.0 {
        return;
    }
    out.push((node, pos.y, pos.y + height));
    for line in tree.lines_for(fragment) {
        let top = pos.y + line.rect.y;
        let bottom = top + line.rect.height;
        if line.rect.height > 0.0 && top.is_finite() && bottom.is_finite() {
            out.push((node, top, bottom));
        }
    }
}

/// Unscrolled document-space vertical ranges of every node fragment and line.
pub fn node_y_ranges(tree: &FragmentTree) -> Vec<(NodeId, f32, f32)> {
    let mut out = Vec::new();
    walk_fragments(tree, &mut |id, fragment| {
        push_fragment_y_ranges(tree, id, fragment, &mut out);
    });
    out
}

#[cfg(test)]
mod tests;
