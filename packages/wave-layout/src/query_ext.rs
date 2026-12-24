// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Additional hit-test, caret, inline geometry, transform, scroll, and sticky queries.

use smallvec::SmallVec;
use wave_dom::NodeId;

use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LineBox, LineItem};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::query::{
    fragment_to_viewport, mat_apply, mat_invert, origin, point_in_clipping_ancestors,
    raw_fragment_to_viewport, rect, rect_contains, scroll_metrics, sticky_offset,
    transform_local_rect, union_rects, HitTestResult, Places, Run, RunText, ScrollState, IDENTITY,
};
use crate::sort::stable_by;
use crate::FragmentId;

pub(crate) fn walk_fragments(tree: &FragmentTree, visit: &mut impl FnMut(FragmentId, &Fragment)) {
    let Some(root) = tree.root() else {
        return;
    };
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        #[cfg(test)]
        crate::lookup_steps::record();
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        visit(id, fragment);
        let mut children = Vec::new();
        let mut child = fragment.first_child;
        while let Some(child_id) = child {
            children.push(child_id);
            child = tree.get(child_id).and_then(|node| node.next_sibling);
        }
        for child_id in children.into_iter().rev() {
            stack.push(child_id);
        }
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
                    if rect_contains(child_rect, point) {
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
        inline_hit_at(tree, frag_id, fragment, local_point).filter(|hit| *hit != base)
    };
    Some((inline, base))
}

/// Where the content of a fragment starts in the viewport, summed on the way down. It only has to
/// tell which fragments are nowhere near a point, and `hits_in_fragment` decides about the rest.
#[derive(Clone, Copy)]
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
        let border = fragment.border_rect;
        let dx = f64::from(border.x) + f64::from(sticky.x);
        let dy = f64::from(border.y) + f64::from(sticky.y);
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

#[derive(Default)]
struct FlowOrder {
    blocks: Vec<FragmentId>,
    floats: Vec<FragmentId>,
    inline: Vec<FragmentId>,
}

impl FlowOrder {
    fn extend_into(self, out: &mut Vec<FragmentId>) {
        out.extend(self.blocks);
        out.extend(self.floats);
        out.extend(self.inline);
    }
}

/// A stacking context, whether the point can be in its own box, and the offset of its content.
#[derive(Clone, Copy)]
struct HitContext {
    id: FragmentId,
    is_near: bool,
    offset: HitOffset,
}

enum ZeroOrder {
    Stack(HitContext),
    Auto(FlowOrder),
}

#[derive(Default)]
struct HitBuckets {
    neg: Vec<(i32, usize, HitContext)>,
    pos0: Vec<(usize, ZeroOrder)>,
    pos: Vec<(i32, usize, HitContext)>,
}

fn collect_hit_order(walk: &HitWalk<'_>, context: HitContext, out: &mut Vec<FragmentId>) {
    let HitContext {
        id: root,
        is_near,
        offset,
    } = context;
    if is_near {
        out.push(root);
    }
    let mut buckets = HitBuckets::default();
    let mut flow = FlowOrder::default();
    let mut counter = 0usize;
    collect_hit_participants(walk, root, offset, &mut counter, &mut flow, &mut buckets);
    stable_by(&mut buckets.neg, &mut |a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    for (_, _, context) in buckets.neg {
        collect_hit_order(walk, context, out);
    }
    flow.extend_into(out);
    buckets.pos0.sort_by_key(|(order, _)| *order);
    for (_, entry) in buckets.pos0 {
        match entry {
            ZeroOrder::Stack(context) => collect_hit_order(walk, context, out),
            ZeroOrder::Auto(local) => local.extend_into(out),
        }
    }
    stable_by(&mut buckets.pos, &mut |a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    for (_, _, context) in buckets.pos {
        collect_hit_order(walk, context, out);
    }
}

fn collect_hit_participants(
    walk: &HitWalk<'_>,
    parent: FragmentId,
    parent_offset: HitOffset,
    counter: &mut usize,
    flow: &mut FlowOrder,
    buckets: &mut HitBuckets,
) {
    let tree = walk.tree;
    let Some(owner) = tree.get(parent).filter(|owner| !owner.skips_contents()) else {
        return;
    };
    let children: Vec<FragmentId> = match parent_offset.scrolled {
        Some((_, oy)) => {
            let local = walk.point.1 - oy;
            match tree.child_index().get(parent) {
                Some(index) => {
                    let mut children = Vec::new();
                    index.visit_rev(local as f32 - 8.0, local as f32 + 8.0, |id| {
                        children.push(id);
                    });
                    children.reverse();
                    children
                }
                None => tree.children(parent).collect(),
            }
        }
        None => tree.children(parent).collect(),
    };
    for child in children {
        let Some(fragment) = tree.get(child) else {
            continue;
        };
        let (is_near, offset) = walk.enter(child, fragment, parent_offset);
        // A generated box can be laid out under a different ancestor. Its source order is still
        // right after its own element, or a tie would put the element's box on top of it.
        let count = *counter;
        let order = || {
            tree.hit_node(child)
                .map(|node| node.index() as usize * 2)
                .or_else(|| {
                    let origin = walk.boxes?.pseudo_origin(fragment.box_id)?;
                    Some(origin.index() as usize * 2 + 1)
                })
                .unwrap_or(u32::MAX as usize + count)
        };
        *counter += 1;
        if fragment.is_stacking_context() {
            let zval = fragment.z_index(tree).unwrap_or(0);
            let context = HitContext {
                id: child,
                is_near,
                offset,
            };
            if zval < 0 {
                buckets.neg.push((zval, order(), context));
            } else if zval > 0 {
                buckets.pos.push((zval, order(), context));
            } else {
                buckets.pos0.push((order(), ZeroOrder::Stack(context)));
            }
        } else if fragment.is_positioned() {
            let mut local = FlowOrder::default();
            collect_hit_participants(walk, child, offset, counter, &mut local, buckets);
            let mut own = Vec::new();
            own.extend(is_near.then_some(child));
            local.extend_into(&mut own);
            if !own.is_empty() {
                let blocks = own;
                let local = FlowOrder {
                    blocks,
                    ..FlowOrder::default()
                };
                buckets.pos0.push((order(), ZeroOrder::Auto(local)));
            }
        } else if fragment.is_float() {
            let mut sub = FlowOrder::default();
            collect_hit_participants(walk, child, offset, counter, &mut sub, buckets);
            flow.floats.extend(is_near.then_some(child));
            sub.extend_into(&mut flow.floats);
        } else if fragment.is_inline_level() {
            let mut sub = FlowOrder::default();
            collect_hit_participants(walk, child, offset, counter, &mut sub, buckets);
            flow.inline.extend(is_near.then_some(child));
            sub.extend_into(&mut flow.inline);
        } else {
            flow.blocks.extend(is_near.then_some(child));
            if fragment.first_child.is_some() {
                collect_hit_participants(walk, child, offset, counter, flow, buckets);
            }
        }
    }
}

/// Return every fragment under the point, topmost first in visual stacking order.
pub fn hit_test_stack(
    tree: &FragmentTree,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> Vec<HitTestResult> {
    hit_candidates(tree, None, hit_point, scroll).collect()
}

pub(crate) fn hit_candidates<'a>(
    tree: &'a FragmentTree,
    boxes: Option<&'a crate::box_tree::BoxTree>,
    hit_point: PhysicalPoint,
    scroll: &'a ScrollState,
) -> impl Iterator<Item = HitTestResult> + 'a {
    let mut order = Vec::new();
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
        let context = HitContext {
            id,
            is_near,
            offset,
        };
        collect_hit_order(&walk, context, &mut order);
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
) -> Option<(f32, (NodeId, usize))> {
    let is_vertical = has_vertical_lines(tree, fragment);
    let (width, height) = (fragment.border_rect.width, fragment.border_rect.height);
    let is_inside = rect_contains(rect(0.0, 0.0, width, height), crate::query::point(lx, ly));
    let (along, box_length, across) = if is_vertical {
        (ly, height, lx)
    } else {
        (lx, width, ly)
    };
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
    let from_box = (along - along.clamp(0.0, box_length.max(0.0))).abs();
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
    let (_, caret) = caret_in_fragment(tree, doc, letter, x, y)?;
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
        let Some((away, caret)) = caret_in_fragment(tree, doc, fragment, lx, ly) else {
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
                out.push(rect(*x, *y, *width, line.rect.height));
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
        let Some(matrix) = fragment_to_viewport(tree, frag_id, Some(scroll)) else {
            continue;
        };
        for line in tree.lines_for(fragment) {
            let mut local = Vec::new();
            text_run_rects_for_line(tree, node, line, &mut local);
            rects.extend(local.into_iter().map(|r| transform_local_rect(matrix, r)));
        }
    }
    union_rects(rects.into_iter())
}

fn union_optional(current: Option<PhysicalRect>, next: PhysicalRect) -> Option<PhysicalRect> {
    let Some(bounds) = current else {
        return Some(next);
    };
    let x0 = bounds.x.min(next.x);
    let y0 = bounds.y.min(next.y);
    let x1 = (bounds.x + bounds.width).max(next.x + next.width);
    let y1 = (bounds.y + bounds.height).max(next.y + next.height);
    Some(rect(x0, y0, x1 - x0, y1 - y0))
}

fn inline_line_rect(tree: &FragmentTree, node: NodeId, line: &LineBox) -> Option<PhysicalRect> {
    let items = tree.line_items(line);
    let mut bounds = None;
    let mut decorations: Vec<(f32, f32)> = Vec::new();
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
        let Some(matrix) = fragment_to_viewport(tree, frag_id, Some(scroll)) else {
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
    let frag_id = *tree.fragments_for_node(node).first()?;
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

/// Clamped scroll bounds `(min_x, max_x, min_y, max_y)` for a node.
pub fn scroll_range(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> Option<(f32, f32, f32, f32)> {
    let metrics = scroll_metrics(tree, node, scroll)?;
    let max_x = (metrics.scroll_width - metrics.client_width).max(0.0);
    let max_y = (metrics.scroll_height - metrics.client_height).max(0.0);
    Some((0.0, max_x, 0.0, max_y))
}

/// Scrollable overflow excess beyond the padding box, as `(x, y)`.
pub fn scroll_overflow_excess(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> Option<(f32, f32)> {
    let metrics = scroll_metrics(tree, node, scroll)?;
    scroll_excess_from_metrics(tree, node, metrics)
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
    let mut out = Vec::new();
    walk_fragments(tree, &mut |id, fragment| {
        if matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
            out.push((id, fragment.node_id));
        }
    });
    out
}

fn sticky_fragment_for(tree: &FragmentTree, node: NodeId) -> Option<FragmentId> {
    tree.fragments_for_node(node)
        .iter()
        .copied()
        .find(|&id| {
            tree.get(id)
                .is_some_and(|f| matches!(f.payload(), FragmentPayload::Sticky(_)))
        })
        .or_else(|| {
            let mut found = None;
            walk_fragments(tree, &mut |id, fragment| {
                if fragment.node_id == Some(node)
                    && matches!(fragment.payload(), FragmentPayload::Sticky(_))
                {
                    found = Some(id);
                }
            });
            found
        })
}

/// Sticky pin shift for a node under the current scroll state.
pub fn sticky_shift_for_node(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> PhysicalPoint {
    sticky_fragment_for(tree, node)
        .and_then(|id| sticky_offset(tree, id, scroll))
        .unwrap_or_default()
}

/// Resolved sticky insets `[top, right, bottom, left]` for a node.
pub fn sticky_resolved_insets(tree: &FragmentTree, node: NodeId) -> Option<[Option<f32>; 4]> {
    let frag_id = sticky_fragment_for(tree, node)?;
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
mod tests {
    use super::*;
    use crate::fragment::{Fragment, FragmentInit, FragmentTree, StickyConstraint};
    use crate::geometry::{PhysicalEdges, PhysicalSize};
    use crate::query::{absolute_border_rect, bounding_client_rect};
    use crate::{BoxId, LayoutEngine};
    use wave_dom::Document;
    use wave_text::bidi_segment::{grapheme_boundaries, utf8_to_utf16_offset};
    use wave_text::TextContext;

    fn node(index: u32) -> NodeId {
        NodeId::from_index(index).expect("node id")
    }

    fn fragment(node_index: Option<u32>, border_rect: PhysicalRect) -> FragmentInit {
        FragmentInit::new(
            BoxId::from_index(0).expect("box id"),
            node_index.map(node),
            border_rect,
        )
    }

    fn add(tree: &mut FragmentTree, node_index: Option<u32>, r: PhysicalRect) -> FragmentId {
        tree.alloc_fragment(fragment(node_index, r))
    }

    fn edit(tree: &mut FragmentTree, id: FragmentId) -> &mut Fragment {
        tree.get_mut(id).expect("fragment")
    }

    fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
        PhysicalRect {
            x,
            y,
            width,
            height,
        }
    }

    fn point(x: f32, y: f32) -> PhysicalPoint {
        PhysicalPoint { x, y }
    }

    fn close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-2,
            "expected {expected}, got {actual}"
        );
    }

    fn layout_html(html: &str) -> (Document, LayoutEngine) {
        let mut doc = Document::from_html(html);
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut engine = LayoutEngine::new();
        engine.layout_document(&doc, &mut text);
        (doc, engine)
    }

    fn query_node(doc: &Document, id: &str) -> NodeId {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector")
            .expect("node")
    }

    fn first_text_child(doc: &Document, parent: NodeId) -> NodeId {
        doc.links(parent)
            .and_then(|links| links.first_child())
            .expect("text child")
    }

    #[test]
    fn hit_test_stack_returns_all_hits_topmost_first() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let flow_a = add(&mut tree, Some(1), rect(0.0, 0.0, 80.0, 80.0));
        let positive = add(&mut tree, Some(2), rect(0.0, 0.0, 10.0, 10.0));
        edit(&mut tree, positive).set_positioned(true);
        edit(&mut tree, positive).set_stacking_context(true);
        tree.set_z_index(positive, Some(5));
        let flow_b = add(&mut tree, Some(3), rect(0.0, 0.0, 70.0, 70.0));
        let negative = add(&mut tree, Some(4), rect(0.0, 0.0, 90.0, 90.0));
        edit(&mut tree, negative).set_stacking_context(true);
        tree.set_z_index(negative, Some(-1));
        let positioned = add(&mut tree, Some(5), rect(0.0, 0.0, 60.0, 60.0));
        edit(&mut tree, positioned).set_positioned(true);
        for child in [flow_a, positive, flow_b, negative, positioned] {
            tree.append_child(root, child);
        }
        tree.set_root(root);
        let scroll = ScrollState::default();
        let hits = hit_test_stack(&tree, point(5.0, 5.0), &scroll);
        let nodes: Vec<_> = hits.iter().map(|hit| hit.node_id).collect();
        assert_eq!(
            nodes,
            vec![
                Some(node(2)),
                Some(node(5)),
                Some(node(3)),
                Some(node(1)),
                Some(node(4)),
                Some(node(0)),
            ]
        );
        let partial = hit_test_stack(&tree, point(65.0, 65.0), &scroll);
        let partial_nodes: Vec<_> = partial.iter().map(|hit| hit.node_id).collect();
        assert_eq!(
            partial_nodes,
            vec![Some(node(3)), Some(node(1)), Some(node(4)), Some(node(0))]
        );
    }

    #[test]
    fn hit_test_stack_skips_hidden_and_pointer_none_fragments() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let hidden = add(&mut tree, Some(1), rect(0.0, 0.0, 50.0, 50.0));
        edit(&mut tree, hidden).set_visibility_hidden(true);
        let none = add(&mut tree, Some(2), rect(0.0, 0.0, 50.0, 50.0));
        edit(&mut tree, none).set_pointer_events_none(true);
        let visible = add(&mut tree, Some(3), rect(0.0, 0.0, 50.0, 50.0));
        for child in [hidden, none, visible] {
            tree.append_child(root, child);
        }
        tree.set_root(root);
        let scroll = ScrollState::default();
        let hits = hit_test_stack(&tree, point(10.0, 10.0), &scroll);
        let nodes: Vec<_> = hits.iter().map(|hit| hit.node_id).collect();
        assert_eq!(nodes, vec![Some(node(3)), Some(node(0))]);
    }

    #[test]
    fn text_node_rect_unions_text_runs_and_scrolls() {
        let (doc, mut engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:300px'>hello world</div></body></html>",
        );
        let div = doc
            .query_selector(doc.root(), "div")
            .expect("selector")
            .expect("div");
        let text = first_text_child(&doc, div);
        let bounds =
            text_node_rect(engine.fragments(), text, engine.scroll()).expect("text node rect");
        let client =
            bounding_client_rect(engine.fragments(), text, engine.scroll()).expect("client rect");
        close(bounds.x, client.x);
        close(bounds.y, client.y);
        close(bounds.width, client.width);
        close(bounds.height, client.height);
        assert!(bounds.width > 0.0 && bounds.height > 0.0);
        let root = engine.fragments().root().expect("root");
        engine.scroll_mut().set(root, point(0.0, 10.0));
        let scrolled =
            text_node_rect(engine.fragments(), text, engine.scroll()).expect("scrolled text rect");
        close(scrolled.y, bounds.y - 10.0);
    }

    #[test]
    fn inline_line_rects_cover_span_and_descendant_text() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:300px'><span id='sp'>hello span</span></div></body></html>",
        );
        let span = query_node(&doc, "sp");
        let rects = inline_line_rects(engine.fragments(), span, engine.scroll());
        assert_eq!(rects.len(), 1);
        assert!(rects[0].width > 0.0 && rects[0].height > 0.0);
        let bounds =
            bounding_client_rect(engine.fragments(), span, engine.scroll()).expect("span bounds");
        close(rects[0].x, bounds.x);
        close(rects[0].width, bounds.width);
    }

    #[test]
    fn caret_from_point_maps_x_to_utf16_offset() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='root' style='width:300px'>hello world</div></body></html>",
        );
        let root = query_node(&doc, "root");
        let text = first_text_child(&doc, root);
        let bounds = text_node_rect(engine.fragments(), text, engine.scroll()).expect("text rect");
        let middle_row = bounds.y + bounds.height * 0.5;
        let left = engine.caret_from_point(&doc, point(bounds.x + 0.1, middle_row));
        assert_eq!(left, Some((text, 0)));
        let right = point(bounds.x + bounds.width - 0.1, middle_row);
        let right = engine.caret_from_point(&doc, right);
        assert_eq!(right, Some((text, 11)));
        let middle = point(bounds.x + bounds.width * 0.5, middle_row);
        let middle = engine.caret_from_point(&doc, middle);
        let middle = middle.expect("middle caret");
        assert_eq!(middle.0, text);
        assert!(middle.1 > 0 && middle.1 < 11, "offset={}", middle.1);

        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='root' style='width:300px'>a😀b</div></body></html>",
        );
        let root = query_node(&doc, "root");
        let text = first_text_child(&doc, root);
        let bounds = text_node_rect(engine.fragments(), text, engine.scroll()).expect("text rect");
        let end = point(
            bounds.x + bounds.width - 0.1,
            bounds.y + bounds.height * 0.5,
        );
        let end = engine.caret_from_point(&doc, end);
        assert_eq!(end, Some((text, 4)));
    }

    #[test]
    fn zero_width_characters_keep_ranges_and_carets_in_order() {
        let ltr = "a\u{301}b\u{6f22}\u{200b}\u{5b57}\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}z";
        let rtl = "\u{5d0}\u{5b8}\u{5d1}\u{5d2}";
        for (source, direction, width) in [(ltr, "ltr", 48.0), (rtl, "rtl", 18.0)] {
            let (doc, engine) = layout_html(&format!(
                "<!doctype html><html><head><style>body{{margin:0}}</style></head><body>\
                 <div id='root' style='width:300px;font-size:10px;direction:{direction}'>\
                 {source}</div></body></html>"
            ));
            let text = first_text_child(&doc, query_node(&doc, "root"));
            let (tree, scroll) = (engine.fragments(), engine.scroll());
            let bounds = text_node_rect(tree, text, scroll).expect("text rect");
            close(bounds.width, width);

            let is_rtl = direction == "rtl";
            let mut pen = 0.0;
            for (start, ch) in source.char_indices() {
                let end = start + ch.len_utf8();
                let offsets = [start, end].map(|byte| utf8_to_utf16_offset(source, byte));
                let offsets = offsets[0]..offsets[1];
                let range = engine.text_rects(&doc, &TextContext::new(), text, offsets)[0];
                let near = if is_rtl {
                    bounds.x + bounds.width - range.x - range.width
                } else {
                    range.x - bounds.x
                };
                close(near, pen);
                pen += range.width;
            }
            close(pen, width);

            let stops: Vec<usize> = grapheme_boundaries(source)
                .into_iter()
                .map(|boundary| utf8_to_utf16_offset(source, boundary as usize))
                .collect();
            let carets: Vec<usize> = (0..width as usize)
                .map(|step| {
                    let along = step as f32 + 0.5;
                    let x = if is_rtl { width - along } else { along };
                    let at = point(bounds.x + x, bounds.y + bounds.height * 0.5);
                    engine.caret_from_point(&doc, at).expect("caret").1
                })
                .collect();
            assert!(carets.is_sorted(), "{direction} {carets:?}");
            assert!(
                carets.iter().all(|caret| stops.contains(caret)),
                "{direction} {carets:?} {stops:?}"
            );
            assert!(carets.contains(&stops[1]), "{direction} {carets:?}");
            assert_eq!(carets.first(), stops.first(), "{direction}");
            assert_eq!(carets.last(), stops.last(), "{direction}");
        }
    }

    #[test]
    fn resize_observer_boxes_reads_fragment_edges() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='box' style='width:100px;height:80px;padding:10px;border:5px solid;\
             box-sizing:border-box;transform:translateX(50px)'></div></body></html>",
        );
        let box_node = query_node(&doc, "box");
        let boxes = resize_observer_boxes(engine.fragments(), box_node).expect("boxes");
        assert_eq!(boxes, [70.0, 50.0, 100.0, 80.0]);
    }

    #[test]
    fn composed_transform_and_doc_position_compose_ancestors() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='outer' style='position:absolute;left:20px;top:30px;transform:translateX(10px)'>\
             <div id='inner' style='width:50px;height:40px;transform:translateY(5px)'></div></div></body></html>",
        );
        let inner = query_node(&doc, "inner");
        let frag_id = *engine
            .fragments()
            .fragments_for_node(inner)
            .first()
            .expect("inner fragment");
        let matrix = composed_transform(engine.fragments(), frag_id);
        let (x, y) = mat_apply(matrix, 0.0, 0.0);
        close(x, 30.0);
        close(y, 35.0);
        assert_eq!(
            doc_position(engine.fragments(), frag_id),
            Some(point(30.0, 35.0))
        );
    }

    #[test]
    fn scroll_range_clamps_to_overflow_excess() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
        let parent = add(&mut tree, Some(1), rect(20.0, 30.0, 200.0, 100.0));
        tree.set_border(
            parent,
            PhysicalEdges {
                top: 3.0,
                right: 2.0,
                bottom: 3.0,
                left: 2.0,
            },
        );
        tree.set_scroll_overflow(
            parent,
            PhysicalSize {
                width: 500.0,
                height: 400.0,
            },
        );
        tree.append_child(root, parent);
        tree.set_root(root);
        let scroll = ScrollState::default();
        assert_eq!(
            scroll_range(&tree, node(1), &scroll),
            Some((0.0, 304.0, 0.0, 306.0))
        );
        assert_eq!(
            scroll_range(&tree, node(0), &scroll),
            Some((0.0, 0.0, 0.0, 0.0))
        );
        assert_eq!(scroll_range(&tree, node(99), &scroll), None);
    }

    #[test]
    fn sticky_nodes_shift_and_resolved_insets() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
        let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
        edit(&mut tree, scroller).set_clips_overflow(true);
        let index = tree.push_sticky(StickyConstraint {
            top: Some(10.0),
            right: Some(5.0),
            bottom: Some(20.0),
            left: Some(15.0),
            containing_block: rect(0.0, 0.0, 300.0, 200.0),
            scroll_container_fragment: Some(scroller),
            ..Default::default()
        });
        let sticky = add(&mut tree, Some(2), rect(0.0, 50.0, 100.0, 40.0));
        edit(&mut tree, sticky).set_payload(FragmentPayload::Sticky(index));
        tree.append_child(root, scroller);
        tree.append_child(scroller, sticky);
        tree.set_root(root);
        let mut scroll = ScrollState::default();
        scroll.set(scroller, point(0.0, 100.0));
        assert_eq!(sticky_nodes(&tree), vec![(sticky, Some(node(2)))]);
        assert_eq!(
            sticky_shift_for_node(&tree, node(2), &scroll),
            point(15.0, 60.0)
        );
        assert_eq!(
            sticky_shift_for_node(&tree, node(0), &scroll),
            point(0.0, 0.0)
        );
        assert_eq!(
            sticky_resolved_insets(&tree, node(2)),
            Some([Some(10.0), Some(5.0), Some(20.0), Some(15.0)])
        );
        assert_eq!(sticky_resolved_insets(&tree, node(0)), None);
        assert_eq!(
            absolute_border_rect(&tree, sticky, &scroll),
            Some(rect(15.0, 10.0, 100.0, 40.0))
        );
    }

    #[test]
    fn node_y_ranges_report_unscrolled_fragment_rows() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let child = add(&mut tree, Some(1), rect(0.0, 50.0, 100.0, 20.0));
        tree.append_child(root, child);
        tree.set_root(root);
        let ranges = node_y_ranges(&tree);
        assert_eq!(ranges, vec![(node(0), 0.0, 100.0), (node(1), 50.0, 70.0)]);
    }
}
