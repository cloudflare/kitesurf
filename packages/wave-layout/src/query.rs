// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Geometry, sticky, scroll, and hit-test queries over the fragment tree.

use wave_dom::NodeId;
use rustc_hash::{FxHashMap, FxHashSet};
use crate::fragment::{FragmentTree, LineItem};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::FragmentId;

mod caret_lines;
mod places;
mod stacking;
mod sticky;
mod text_rects;
mod transforms;

pub use crate::query_ext::*;
pub use caret_lines::{Caret, LinePart, LineStep};
pub(crate) use places::{Places, Rows, EVERYWHERE};
pub(crate) use stacking::{collect_stacking, collect_stacking_order, StackingWalk};
pub use sticky::{compute_sticky_offset, sticky_chain, sticky_raw_insets, StickyChain};
pub(crate) use sticky::{
    anchor_scroll_shift, own_sticky_shift, sticky_fragment_for_node, sticky_offset,
};
pub(crate) use text_rects::Run;
pub use text_rects::RunText;
pub(crate) use transforms::{
    fragment_to_viewport, lines_to_viewport, mat_apply, mat_invert, mat_mul, mat_translate, origin,
    own_line_scroll, raw_fragment_to_viewport, transform_about, transform_local_rect,
    viewport_pixel_to_local, viewport_to_local, Mat, IDENTITY,
};
use sticky::is_sticky;
use transforms::{fragment_to_viewport_for_rect, transform_client_rect, RectTransform};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScrollState {
    offsets: FxHashMap<FragmentId, PhysicalPoint>,
}

impl ScrollState {
    pub fn get(&self, fragment_id: FragmentId) -> PhysicalPoint {
        self.offsets.get(&fragment_id).copied().unwrap_or_default()
    }

    pub fn set(&mut self, fragment_id: FragmentId, offset: PhysicalPoint) {
        self.offsets.insert(fragment_id, offset);
    }

    pub(crate) fn forget(&mut self, freed: &FxHashSet<FragmentId>) {
        self.offsets.retain(|id, _| !freed.contains(id));
    }

    pub(crate) fn offsets(&self) -> impl Iterator<Item = (FragmentId, PhysicalPoint)> + '_ {
        self.offsets.iter().map(|(&id, &offset)| (id, offset))
    }

    /// The fragments that are scrolled to another place than in `before`. Only what was ever
    /// scrolled has an entry, so this looks at no other fragment.
    pub fn changed_since(&self, before: &Self) -> Vec<FragmentId> {
        let has_moved = |id: &FragmentId| {
            let (old, new) = (before.get(*id), self.get(*id));
            (old.x - new.x).abs() > 0.001 || (old.y - new.y).abs() > 0.001
        };
        let gone = before.offsets.keys();
        let gone = gone.filter(|id| !self.offsets.contains_key(id));
        let ids = self.offsets.keys().chain(gone);
        ids.copied().filter(has_moved).collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OffsetMetrics {
    pub offset_left: f32,
    pub offset_top: f32,
    pub offset_width: f32,
    pub offset_height: f32,
    pub offset_parent: Option<NodeId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollMetrics {
    pub client_width: f32,
    pub client_height: f32,
    pub scroll_width: f32,
    pub scroll_height: f32,
    pub scroll_left: f32,
    pub scroll_top: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HitTestResult {
    pub fragment_id: FragmentId,
    pub node_id: Option<NodeId>,
}

fn layout_origin(tree: &FragmentTree, frag_id: FragmentId) -> Option<(f32, f32)> {
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    let mut current = Some(frag_id);
    while let Some(id) = current {
        let fragment = tree.get(id)?;
        x += fragment.border_rect.x;
        y += fragment.border_rect.y;
        current = fragment.parent;
    }
    Some((x, y))
}

pub fn absolute_layout_rect(tree: &FragmentTree, frag_id: FragmentId) -> Option<PhysicalRect> {
    let fragment = tree.get(frag_id)?;
    let (x, y) = layout_origin(tree, frag_id)?;
    Some(rect(
        x,
        y,
        fragment.border_rect.width,
        fragment.border_rect.height,
    ))
}

pub(crate) fn union_rects(rects: impl Iterator<Item = PhysicalRect>) -> Option<PhysicalRect> {
    let mut rects = rects;
    let mut bounds = rects.next()?;
    for next in rects {
        let x0 = bounds.x.min(next.x);
        let y0 = bounds.y.min(next.y);
        let x1 = (bounds.x + bounds.width).max(next.x + next.width);
        let y1 = (bounds.y + bounds.height).max(next.y + next.height);
        bounds = rect(x0, y0, x1 - x0, y1 - y0);
    }
    Some(bounds)
}

/// The rects of an inline element that blocks split, one for each line piece and each run of
/// blocks. Next to a run of blocks that has no line piece, an empty rect stands for it.
fn split_inline_rects(
    tree: &FragmentTree,
    node: NodeId,
    block_rect: impl Fn(FragmentId) -> Option<PhysicalRect>,
    mut push_lines: impl FnMut(FragmentId, &mut Vec<PhysicalRect>),
) -> Vec<PhysicalRect> {
    let mut rects = Vec::new();
    let mut end_of_blocks = None;
    let parts = tree.split_parts(node);
    for &part in &parts {
        if tree.split_block_node(part).is_none() {
            let count = rects.len();
            push_lines(part, &mut rects);
            if rects.len() > count {
                end_of_blocks = None;
            }
            continue;
        }
        let Some(block) = block_rect(part) else {
            continue;
        };
        let (above, below) = split_block_margins(tree, part);
        if rects.is_empty() || end_of_blocks.is_some() {
            rects.push(rect(block.x, block.y - above, 0.0, 0.0));
        }
        rects.push(block);
        end_of_blocks = Some(rect(block.x, block.y + block.height + below, 0.0, 0.0));
    }
    for frag_id in tree.inline_fragments_for_node(node) {
        if parts.contains(&frag_id) || tree.split_block_node(frag_id).is_some() {
            continue;
        }
        push_lines(frag_id, &mut rects);
    }
    rects.extend(end_of_blocks);
    rects
}

/// How far the empty pieces around a run of blocks are from it. The margin above lies between
/// them only at the start of a container; elsewhere it collapses with the one before.
pub(crate) fn split_block_margins(tree: &FragmentTree, block: FragmentId) -> (f32, f32) {
    let margins = tree.get(block).and_then(|fragment| {
        let parent = tree.get(fragment.parent?)?;
        // Out-of-flow boxes come after every other child.
        let in_flow = |id: &FragmentId| tree.get(*id).is_some_and(|child| !child.is_float());
        let is_first = tree.children(fragment.parent?).find(in_flow) == Some(block);
        let content_top = parent.border(tree).top + parent.padding(tree).top;
        let above = if is_first {
            (fragment.border_rect.y - content_top).max(0.0)
        } else {
            0.0
        };
        Some((above, fragment.margin(tree).bottom))
    });
    margins.unwrap_or_default()
}

/// The offset box of an inline element: at its first rect, as large as all that are not empty.
fn offset_box(rects: Vec<PhysicalRect>) -> Option<PhysicalRect> {
    let first = *rects.first()?;
    let sized = |rect: &PhysicalRect| rect.width > 0.0 || rect.height > 0.0;
    let bounds = union_rects(rects.into_iter().filter(sized)).unwrap_or(first);
    Some(rect(first.x, first.y, bounds.width, bounds.height))
}

/// The offset box of an inline element that blocks split, or `None` for any other.
pub fn split_inline_offset_box(tree: &FragmentTree, node: NodeId) -> Option<PhysicalRect> {
    if tree.split_parts(node).is_empty() {
        return None;
    }
    offset_box(node_layout_rects(tree, node))
}

fn node_layout_rects(tree: &FragmentTree, node: NodeId) -> Vec<PhysicalRect> {
    if !tree.split_parts(node).is_empty() {
        return split_inline_rects(
            tree,
            node,
            |part| absolute_layout_rect(tree, part),
            |part, rects| push_line_layout_rects(tree, node, part, rects),
        );
    }
    let mut rects: Vec<PhysicalRect> = tree
        .fragments_for_node(node)
        .iter()
        .filter_map(|&frag_id| absolute_layout_rect(tree, frag_id))
        .collect();
    for frag_id in tree.inline_fragments_for_node(node) {
        push_line_layout_rects(tree, node, frag_id, &mut rects);
    }
    rects
}

fn push_line_layout_rects(
    tree: &FragmentTree,
    node: NodeId,
    frag_id: FragmentId,
    rects: &mut Vec<PhysicalRect>,
) {
    let Some(fragment) = tree.get(frag_id) else {
        return;
    };
    let Some((origin_x, origin_y)) = layout_origin(tree, frag_id) else {
        return;
    };
    for line in tree.lines_for(fragment) {
        for item in tree.line_items(line) {
            match item {
                LineItem::TextRun {
                    node_id,
                    x,
                    y,
                    width,
                    ..
                } if *node_id == Some(node) => {
                    rects.push(rect(origin_x + *x, origin_y + *y, *width, line.rect.height));
                }
                LineItem::InlineBoxDecoration {
                    node_id,
                    rect: local,
                    ..
                } if *node_id == Some(node) => {
                    rects.push(rect(
                        origin_x + local.x,
                        origin_y + local.y,
                        local.width,
                        local.height,
                    ));
                }
                LineItem::AtomicBox { fragment_id, .. }
                    if tree.get(*fragment_id).and_then(|f| f.node_id) == Some(node) =>
                {
                    if let Some(r) = absolute_layout_rect(tree, *fragment_id) {
                        rects.push(r);
                    }
                }
                _ => {}
            }
        }
    }
}

pub fn absolute_border_rect(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> Option<PhysicalRect> {
    let fragment = tree.get(frag_id)?;
    let local = rect(
        0.0,
        0.0,
        fragment.border_rect.width,
        fragment.border_rect.height,
    );
    let transform = fragment_to_viewport_for_rect(tree, frag_id, Some(scroll))?;
    transform_client_rect(tree, frag_id, Some(scroll), transform, local)
}

fn node_rects(tree: &FragmentTree, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
    if !tree.split_parts(node).is_empty() {
        return split_inline_rects(
            tree,
            node,
            |part| absolute_border_rect(tree, part, scroll),
            |part, rects| push_line_rects(tree, node, part, scroll, rects),
        );
    }
    let mut rects: Vec<PhysicalRect> = tree
        .fragments_for_node(node)
        .iter()
        .filter_map(|&frag_id| absolute_border_rect(tree, frag_id, scroll))
        .collect();
    let inline_ids: Vec<FragmentId> = tree.inline_fragments_for_node(node).collect();
    for frag_id in inline_ids {
        push_line_rects(tree, node, frag_id, scroll, &mut rects);
    }
    rects
}

fn push_line_rects(
    tree: &FragmentTree,
    node: NodeId,
    frag_id: FragmentId,
    scroll: &ScrollState,
    rects: &mut Vec<PhysicalRect>,
) {
    let Some(fragment) = tree.get(frag_id) else {
        return;
    };
    let Some(transform) = fragment_to_viewport_for_rect(tree, frag_id, Some(scroll)) else {
        return;
    };
    let own = own_line_scroll(tree, frag_id, scroll);
    for line in tree.lines_for(fragment) {
        for item in tree.line_items(line) {
            collect_line_item_rect(
                tree,
                node,
                frag_id,
                scroll,
                transform,
                own,
                line.rect.height,
                item,
                rects,
            );
        }
    }
}

fn collect_line_item_rect(
    tree: &FragmentTree,
    node: NodeId,
    frag_id: FragmentId,
    scroll: &ScrollState,
    transform: RectTransform,
    own: PhysicalPoint,
    line_height: f32,
    item: &LineItem,
    rects: &mut Vec<PhysicalRect>,
) {
    match item {
        LineItem::TextRun {
            node_id,
            x,
            y,
            width,
            ..
        } if *node_id == Some(node) => {
            let local = rect(*x - own.x, *y - own.y, *width, line_height);
            if let Some(r) = transform_client_rect(tree, frag_id, Some(scroll), transform, local) {
                rects.push(r);
            }
        }
        LineItem::InlineBoxDecoration {
            node_id,
            rect: local,
            ..
        } if *node_id == Some(node) => {
            let local = rect(local.x - own.x, local.y - own.y, local.width, local.height);
            if let Some(r) = transform_client_rect(tree, frag_id, Some(scroll), transform, local) {
                rects.push(r);
            }
        }
        // The box of an atomic inline is a fragment of its own, so its rect is there already. A
        // copied layout also finds the line by its node, and would give the box a second time.
        _ => {}
    }
}

pub fn bounding_client_rect(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> Option<PhysicalRect> {
    if let [id] = tree.fragments_for_node(node) {
        if tree.inline_fragment_for_node(node).is_none() {
            return absolute_border_rect(tree, *id, scroll);
        }
    }
    let rects = node_rects(tree, node, scroll);
    // Empty pieces do not stretch the bounds of a box that has others.
    let shown = |rect: &PhysicalRect| rect.width > 0.0 && rect.height > 0.0;
    union_rects(rects.iter().copied().filter(shown)).or_else(|| rects.last().copied())
}

pub fn client_rects(tree: &FragmentTree, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
    node_rects(tree, node, scroll)
}

pub fn offset_metrics(tree: &FragmentTree, node: NodeId) -> Option<OffsetMetrics> {
    let fragments = tree.fragments_for_node(node);
    let first = fragments
        .first()
        .copied()
        .or_else(|| {
            let mut parts = tree.split_parts(node).into_iter();
            parts.find(|&part| tree.split_block_node(part).is_some())
        })
        .or_else(|| tree.inline_fragment_for_node(node))?;
    let first_fragment = tree.get(first)?;
    let inline_fallback = fragments.is_empty() && tree.split_block_node(first).is_none();
    let bounds = if fragments.is_empty() {
        offset_box(node_layout_rects(tree, node))?
    } else {
        union_rects(node_layout_rects(tree, node).into_iter())?
    };
    if first_fragment.offset_root() {
        return Some(OffsetMetrics {
            offset_left: bounds.x,
            offset_top: bounds.y,
            offset_width: bounds.width,
            offset_height: bounds.height,
            offset_parent: None,
        });
    }
    let mut reference = None;
    let mut table_candidate = None;
    let mut body_candidate = None;
    let mut current = if inline_fallback {
        Some(first)
    } else {
        first_fragment.parent
    };
    while let Some(id) = current {
        let fragment = tree.get(id)?;
        if fragment.is_positioned() {
            reference = Some(id);
            break;
        }
        if table_candidate.is_none() && fragment.is_table_part() {
            table_candidate = Some(id);
        }
        if body_candidate.is_none() && fragment.is_body() {
            body_candidate = Some(id);
        }
        current = fragment.parent;
    }
    let reference = reference
        .or(table_candidate)
        .or(body_candidate)
        .or(tree.root())
        .unwrap_or(first);
    if let Some(element) = tree.split_block_node(reference) {
        let origin = node_layout_rects(tree, element).into_iter().next()?;
        return Some(OffsetMetrics {
            offset_left: bounds.x - origin.x,
            offset_top: bounds.y - origin.y,
            offset_width: bounds.width,
            offset_height: bounds.height,
            offset_parent: Some(element),
        });
    }
    let reference_rect = absolute_layout_rect(tree, reference)?;
    let reference_fragment = tree.get(reference)?;
    let reference_border = reference_fragment.border(tree);
    let padding_edge_x = reference_rect.x + reference_border.left;
    let padding_edge_y = reference_rect.y + reference_border.top;
    Some(OffsetMetrics {
        offset_left: bounds.x - padding_edge_x,
        offset_top: bounds.y - padding_edge_y,
        offset_width: bounds.width,
        offset_height: bounds.height,
        offset_parent: reference_fragment.node_id,
    })
}

/// Visit the fragments below `start` with the matrix that places each one, composed on the way
/// down from `start_matrix`. `visit` returns whether to go on into the fragment's children.
pub fn visit_placed_fragments(
    tree: &FragmentTree,
    start: FragmentId,
    start_matrix: [f32; 6],
    mut visit: impl FnMut(FragmentId, &crate::fragment::Fragment, [f32; 6]) -> bool,
) {
    let mut stack: Vec<(FragmentId, Mat)> = tree
        .children(start)
        .map(|child| (child, start_matrix))
        .collect();
    while let Some((id, outer)) = stack.pop() {
        #[cfg(test)]
        crate::lookup_steps::record();
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        let position = mat_translate(fragment.border_rect.x, fragment.border_rect.y);
        let own = match tree.transform(id) {
            Some(transform) => {
                let origin = tree.transform_origin_pct(id);
                let ox = fragment.border_rect.width * origin[0];
                let oy = fragment.border_rect.height * origin[1];
                mat_mul(position, transform_about(transform, ox, oy))
            }
            None => position,
        };
        let matrix = mat_mul(outer, own);
        if visit(id, fragment, matrix) {
            stack.extend(tree.children(id).map(|child| (child, matrix)));
        }
    }
}

fn transformed_scroll_extent(tree: &FragmentTree, container: FragmentId) -> (f32, f32) {
    if !tree.has_transforms() {
        return (0.0, 0.0);
    }
    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;
    let mut has_transform = false;
    visit_placed_fragments(tree, container, IDENTITY, |id, fragment, matrix| {
        if fragment.is_fixed_position() {
            return false;
        }
        has_transform |= tree.transform(id).is_some();
        let size = fragment.border_rect;
        let bbox = transform_local_rect(matrix, rect(0.0, 0.0, size.width, size.height));
        max_x = max_x.max(bbox.x + bbox.width);
        max_y = max_y.max(bbox.y + bbox.height);
        !fragment.clips_overflow()
    });
    if has_transform {
        (max_x, max_y)
    } else {
        (0.0, 0.0)
    }
}

pub fn scroll_metrics(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> Option<ScrollMetrics> {
    let fragments = tree.fragments_for_node(node);
    let Some(&frag_id) = fragments.first() else {
        let bounds = union_rects(node_layout_rects(tree, node).into_iter())?;
        return Some(ScrollMetrics {
            client_width: bounds.width,
            client_height: bounds.height,
            scroll_width: bounds.width,
            scroll_height: bounds.height,
            scroll_left: 0.0,
            scroll_top: 0.0,
        });
    };
    let fragment = tree.get(frag_id)?;
    let border = fragment.border(tree);
    let mut scroll_overflow = fragment.scroll_overflow(tree);
    let (extent_w, extent_h) = transformed_scroll_extent(tree, frag_id);
    scroll_overflow.width = scroll_overflow.width.max(extent_w);
    scroll_overflow.height = scroll_overflow.height.max(extent_h);
    let client_width = (fragment.border_rect.width - border.left - border.right).max(0.0);
    let client_height = (fragment.border_rect.height - border.top - border.bottom).max(0.0);
    let offset = scroll.get(frag_id);
    Some(ScrollMetrics {
        client_width,
        client_height,
        scroll_width: scroll_overflow.width.max(client_width),
        scroll_height: scroll_overflow.height.max(client_height),
        scroll_left: offset.x,
        scroll_top: offset.y,
    })
}

pub fn hit_test(
    tree: &FragmentTree,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> Option<HitTestResult> {
    hit_candidates(tree, None, hit_point, scroll).next()
}

pub(crate) fn point_in_clipping_ancestors(
    tree: &FragmentTree,
    frag_id: FragmentId,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> bool {
    let Some(fragment) = tree.get(frag_id) else {
        return false;
    };
    let is_fixed = |candidate: &crate::fragment::Fragment| {
        candidate.is_fixed_position()
            || (candidate.offset_root() && candidate.is_positioned() && !candidate.is_body())
    };
    let mut fixed_skip = is_fixed(fragment);
    let mut current = fragment.parent;
    while let Some(id) = current {
        let Some(ancestor) = tree.get(id) else {
            break;
        };
        if tree.root() == Some(id) {
            break;
        }
        let ancestor_fixed = is_fixed(ancestor);
        if fixed_skip && tree.fixed_cb(id) {
            fixed_skip = false;
        }
        if ancestor.clips_overflow() && !fixed_skip {
            let border = ancestor.border(tree);
            let local_padding = PhysicalRect {
                x: border.left,
                y: border.top,
                width: (ancestor.border_rect.width - border.left - border.right).max(0.0),
                height: (ancestor.border_rect.height - border.top - border.bottom).max(0.0),
            };
            let pixel = viewport_pixel_to_local(tree, id, Some(scroll), hit_point.x, hit_point.y);
            if !pixel.is_some_and(|pixel| rects_overlap(local_padding, pixel)) {
                return false;
            }
        }
        if ancestor_fixed {
            fixed_skip = true;
        }
        current = ancestor.parent;
    }
    true
}

pub(crate) fn rect_contains(rect: PhysicalRect, point: PhysicalPoint) -> bool {
    let inside_x = point.x >= rect.x && point.x < rect.x + rect.width;
    let inside_y = point.y >= rect.y && point.y < rect.y + rect.height;
    inside_x && inside_y
}
pub(crate) fn rects_overlap(a: PhysicalRect, b: PhysicalRect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}
pub(crate) use crate::fc::rect;
pub(crate) fn point(x: f32, y: f32) -> PhysicalPoint {
    PhysicalPoint { x, y }
}
#[cfg(test)]
mod line_lookup_tests;
#[cfg(test)]
mod placed_fragment_tests;
#[cfg(test)]
mod sticky_tests;
#[cfg(test)]
mod tests;
