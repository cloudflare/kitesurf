// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sticky positioning offsets and their scrollports.

use smallvec::SmallVec;
use wave_dom::NodeId;

use crate::fragment::{FragmentPayload, FragmentTree, StickyConstraint};
use crate::geometry::{PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::style_extract::LengthPctAuto;
use crate::FragmentId;

use super::{layout_origin, point, rect, sticky_nodes, ScrollState};

pub(super) fn is_sticky(fragment: &crate::fragment::Fragment) -> bool {
    matches!(fragment.payload(), FragmentPayload::Sticky(_))
}

/// Shift of an anchored fragment by the scroll between its anchor and its containing block.
/// Scroll containers that move both are left out, and a fixed box also counts the root.
pub(crate) fn anchor_scroll_shift(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> PhysicalPoint {
    let mut shift = PhysicalPoint::default();
    let Some(fragment) = tree.get(frag_id).filter(|f| f.is_anchored()) else {
        return shift;
    };
    let Some((anchor, axes)) = tree.anchor_link(frag_id) else {
        return shift;
    };
    let Some(anchor) = tree.get(anchor).filter(|a| !a.is_fixed_position()) else {
        return shift;
    };
    let fixed = fragment.is_fixed_position();
    let mut current = anchor.parent;
    while let Some((id, step)) = current.and_then(|id| Some((id, tree.get(id)?))) {
        if !fixed && Some(id) == fragment.parent {
            break;
        }
        if step.clips_overflow() || (fixed && tree.root() == Some(id)) {
            let offset = scroll.get(id);
            shift.x -= offset.x;
            shift.y -= offset.y;
        }
        current = (!step.is_fixed_position()).then_some(step.parent).flatten();
    }
    shift.x *= f32::from(axes & 1);
    shift.y *= f32::from((axes >> 1) & 1);
    shift
}

/// Offset of a sticky fragment itself, without the sticky boxes around it.
pub(crate) fn own_sticky_shift(
    tree: &FragmentTree,
    id: FragmentId,
    fragment: &crate::fragment::Fragment,
    scroll: &ScrollState,
) -> PhysicalPoint {
    if !is_sticky(fragment) {
        return PhysicalPoint::default();
    }
    next_sticky_shift(tree, id, scroll, &mut None)
}

/// Offset of the next sticky box on a walk to the root. The innermost one resolves the whole
/// chain, and the walk then meets the others in the order the chain pops them.
pub(super) fn next_sticky_shift(
    tree: &FragmentTree,
    id: FragmentId,
    scroll: &ScrollState,
    chain: &mut Option<StickyChain>,
) -> PhysicalPoint {
    let chain = chain.get_or_insert_with(|| sticky_chain(tree, id, scroll));
    chain.pop().map(|(_, shift)| shift).unwrap_or_default()
}

pub fn compute_sticky_offset(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> PhysicalPoint {
    let sticky = sticky_offset(tree, frag_id, scroll).unwrap_or_default();
    let anchor = anchor_scroll_shift(tree, frag_id, scroll);
    PhysicalPoint {
        x: sticky.x + anchor.x,
        y: sticky.y + anchor.y,
    }
}

/// Offsets of the sticky boxes from the root down to one fragment, outermost first.
/// Popping it gives them in the order a walk up the tree meets their boxes.
pub type StickyChain = SmallVec<[(FragmentId, PhysicalPoint); 4]>;

/// What a sticky box needs to resolve its offset: the scroll state and the offsets of the
/// sticky boxes around it, outermost first.
#[derive(Clone, Copy)]
pub(super) struct StickyContext<'a> {
    pub(super) scroll: &'a ScrollState,
    pub(super) outer: &'a [(FragmentId, PhysicalPoint)],
}

/// Resolve every sticky box from the root to `id` once. An offset reads each one outside it three
/// to five times, so resolving them again for each read costs 4^depth or 6^depth.
pub fn sticky_chain(tree: &FragmentTree, id: FragmentId, scroll: &ScrollState) -> StickyChain {
    let mut chain = StickyChain::new();
    let mut current = Some(id);
    while let Some((id, fragment)) = current.and_then(|id| Some((id, tree.get(id)?))) {
        if is_sticky(fragment) {
            chain.push((id, PhysicalPoint::default()));
        }
        current = fragment.parent;
    }
    chain.reverse();
    for index in 0..chain.len() {
        let (outer, inner) = chain.split_at_mut(index);
        let context = StickyContext { scroll, outer };
        let (id, offset) = &mut inner[0];
        *offset = resolve_sticky_offset(tree, *id, context).unwrap_or_default();
    }
    chain
}

fn sticky_layout_shift(
    tree: &FragmentTree,
    frag_id: FragmentId,
    context: StickyContext<'_>,
    include_self: bool,
) -> Option<PhysicalPoint> {
    let mut outer = context.outer.iter().rev();
    let mut total = PhysicalPoint::default();
    let mut current = if include_self {
        Some(frag_id)
    } else {
        tree.get(frag_id)?.parent
    };
    while let Some(id) = current {
        let fragment = tree.get(id)?;
        if is_sticky(fragment) {
            // A table part names its containing block, which nothing here proves to be around it.
            // A sticky box missing from the known offsets resolves a chain of its own.
            let known = outer.find(|(outer_id, _)| *outer_id == id);
            let shift = known.map_or_else(
                || compute_sticky_offset(tree, id, context.scroll),
                |(_, shift)| *shift,
            );
            total.x += shift.x;
            total.y += shift.y;
        }
        current = fragment.parent;
    }
    Some(total)
}

fn layout_point(tree: &FragmentTree, frag_id: FragmentId) -> Option<PhysicalPoint> {
    let (x, y) = layout_origin(tree, frag_id)?;
    Some(point(x, y))
}

fn sticky_static_origin(
    tree: &FragmentTree,
    frag_id: FragmentId,
    context: StickyContext<'_>,
) -> Option<PhysicalPoint> {
    let mut static_origin = layout_point(tree, frag_id)?;
    let shift = sticky_layout_shift(tree, frag_id, context, false)?;
    static_origin.x += shift.x;
    static_origin.y += shift.y;
    Some(static_origin)
}

fn sticky_axis_container(
    tree: &FragmentTree,
    frag_id: FragmentId,
    stored: Option<FragmentId>,
) -> Option<FragmentId> {
    if let Some(id) = stored {
        if id == frag_id || is_fragment_ancestor(tree, frag_id, id) {
            return Some(id);
        }
    }
    let mut current = tree.get(frag_id)?.parent;
    while let Some(id) = current {
        let fragment = tree.get(id)?;
        if fragment.clips_overflow() {
            return Some(id);
        }
        if fragment.is_fixed_position() {
            return tree.root();
        }
        current = fragment.parent;
    }
    tree.root()
}

fn is_fragment_ancestor(tree: &FragmentTree, frag_id: FragmentId, candidate: FragmentId) -> bool {
    let mut current = tree.get(frag_id).and_then(|fragment| fragment.parent);
    while let Some(id) = current {
        if id == candidate {
            return true;
        }
        current = tree.get(id).and_then(|fragment| fragment.parent);
    }
    false
}

fn fixed_ancestor_before(tree: &FragmentTree, frag_id: FragmentId, container: FragmentId) -> bool {
    let mut current = tree.get(frag_id).and_then(|fragment| fragment.parent);
    while let Some(id) = current {
        if id == container {
            return false;
        }
        let Some(fragment) = tree.get(id) else {
            return false;
        };
        if fragment.is_fixed_position() {
            return true;
        }
        current = fragment.parent;
    }
    false
}

fn sticky_axis_port(
    tree: &FragmentTree,
    frag_id: FragmentId,
    container: FragmentId,
    context: StickyContext<'_>,
    horizontal: bool,
) -> Option<(f32, f32)> {
    let frame = tree.get(container)?;
    let mut base = layout_point(tree, container)?;
    if container != frag_id {
        let shift = sticky_layout_shift(tree, container, context, true).unwrap_or_default();
        base.x += shift.x;
        base.y += shift.y;
    }
    let border = frame.border(tree);
    let use_padding = tree.root() != Some(container) && frame.clips_overflow();
    let padding = if use_padding {
        frame.padding(tree)
    } else {
        crate::geometry::PhysicalEdges::default()
    };
    let offset = if fixed_ancestor_before(tree, frag_id, container) {
        PhysicalPoint::default()
    } else {
        context.scroll.get(container)
    };
    if tree.root() == Some(container) {
        // The page scrolls in the viewport, and the box of its root is as high as all of it.
        let viewport = tree.viewport();
        return Some(if horizontal {
            (offset.x, viewport.width)
        } else {
            (offset.y, viewport.height)
        });
    }
    if horizontal {
        let start = base.x + border.left + padding.left + offset.x;
        let size =
            (frame.border_rect.width - border.left - border.right - padding.left - padding.right)
                .max(0.0);
        Some((start, size))
    } else {
        let start = base.y + border.top + padding.top + offset.y;
        let size =
            (frame.border_rect.height - border.top - border.bottom - padding.top - padding.bottom)
                .max(0.0);
        Some((start, size))
    }
}

fn sticky_containing_block(
    tree: &FragmentTree,
    frag_id: FragmentId,
    constraint: &StickyConstraint,
    context: StickyContext<'_>,
) -> Option<PhysicalRect> {
    let sticky_fragment = tree.get(frag_id)?;
    let cb_id = if sticky_fragment.is_table_part() {
        constraint
            .containing_block_fragment
            .or(sticky_fragment.parent)
    } else {
        sticky_fragment
            .parent
            .or(constraint.containing_block_fragment)
    };
    let Some(cb_id) = cb_id else {
        return Some(inset_by_sticky_margins(
            tree,
            frag_id,
            sticky_fragment,
            constraint.containing_block,
            context,
        ));
    };
    let fragment = tree.get(cb_id)?;
    let base = layout_point(tree, cb_id)?;
    let shift = sticky_layout_shift(tree, cb_id, context, true)?;
    let border = rect(
        base.x + shift.x,
        base.y + shift.y,
        fragment.border_rect.width,
        fragment.border_rect.height,
    );
    let cb = if fragment.clips_overflow() {
        scroll_container_content_rect(tree, cb_id, border)
    } else {
        let edges = fragment.border(tree);
        let padding = fragment.padding(tree);
        rect(
            border.x + edges.left + padding.left,
            border.y + edges.top + padding.top,
            (border.width - edges.left - edges.right - padding.left - padding.right).max(0.0),
            (border.height - edges.top - edges.bottom - padding.top - padding.bottom).max(0.0),
        )
    };
    Some(inset_by_sticky_margins(
        tree,
        frag_id,
        sticky_fragment,
        cb,
        context,
    ))
}

fn inset_by_sticky_margins(
    tree: &FragmentTree,
    frag_id: FragmentId,
    sticky_fragment: &crate::fragment::Fragment,
    cb: PhysicalRect,
    context: StickyContext<'_>,
) -> PhysicalRect {
    let margin = sticky_fragment.margin(tree);
    let base = layout_point(tree, frag_id).unwrap_or_else(|| point(cb.x, cb.y));
    let ancestor = sticky_layout_shift(tree, frag_id, context, false).unwrap_or_default();
    let origin = point(base.x + ancestor.x, base.y + ancestor.y);
    let size = (
        sticky_fragment.border_rect.width,
        sticky_fragment.border_rect.height,
    );
    let effective = |value: f32, distance: f32| {
        if distance < value {
            distance.max(0.0)
        } else {
            value
        }
    };
    let left = effective(margin.left, origin.x - margin.left - cb.x);
    let right = effective(
        margin.right,
        cb.x + cb.width - (origin.x + size.0 + margin.right),
    );
    let top = effective(margin.top, origin.y - margin.top - cb.y);
    let bottom = effective(
        margin.bottom,
        cb.y + cb.height - (origin.y + size.1 + margin.bottom),
    );
    rect(
        cb.x + left,
        cb.y + top,
        (cb.width - left - right).max(0.0),
        (cb.height - top - bottom).max(0.0),
    )
}

fn scroll_container_content_rect(
    tree: &FragmentTree,
    cb_id: FragmentId,
    border: PhysicalRect,
) -> PhysicalRect {
    let Some(fragment) = tree.get(cb_id) else {
        return border;
    };
    let edges = fragment.border(tree);
    let padding = fragment.padding(tree);
    let scroll = fragment.scroll_overflow(tree);
    let content_w =
        (border.width - edges.left - edges.right - padding.left - padding.right).max(0.0);
    let content_h =
        (border.height - edges.top - edges.bottom - padding.top - padding.bottom).max(0.0);
    let overflow_w = if scroll.width > border.width {
        (scroll.width - padding.right - edges.left - padding.left).max(content_w)
    } else {
        content_w
    };
    let overflow_h = if scroll.height > border.height {
        (scroll.height - padding.bottom - edges.top - padding.top).max(content_h)
    } else {
        content_h
    };
    let (min_x, min_y) = child_min_origin(tree, cb_id);
    let origin_x = if min_x < 0.0 {
        border.x + min_x
    } else {
        border.x + edges.left + padding.left
    };
    let origin_y = if min_y < 0.0 {
        border.y + min_y
    } else {
        border.y + edges.top + padding.top
    };
    rect(origin_x, origin_y, overflow_w, overflow_h)
}

fn child_min_origin(tree: &FragmentTree, parent: FragmentId) -> (f32, f32) {
    let mut min_x = 0.0f32;
    let mut min_y = 0.0f32;
    for child in tree.children(parent) {
        if let Some(frag) = tree.get(child) {
            min_x = min_x.min(frag.border_rect.x);
            min_y = min_y.min(frag.border_rect.y);
        }
    }
    (min_x, min_y)
}

/// Resolve a sticky node's insets against its per-axis scrollport before
/// over-constraint adjustment, for `getComputedStyle`.
pub fn sticky_raw_insets(
    tree: &FragmentTree,
    node: NodeId,
    inset: [LengthPctAuto; 4],
    viewport: PhysicalSize,
) -> Option<[Option<f32>; 4]> {
    let frag_id = sticky_fragment_for_node(tree, node)?;
    let fragment = tree.get(frag_id)?;
    let FragmentPayload::Sticky(index) = fragment.payload() else {
        return None;
    };
    let constraint = tree.sticky(index)?;
    let vertical = sticky_axis_container(tree, frag_id, constraint.scroll_container_fragment);
    let horizontal = if fragment.is_table_part() {
        vertical
    } else {
        sticky_axis_container(tree, frag_id, constraint.containing_block_fragment).or(vertical)
    };
    let cb = constraint.containing_block;
    let port_w = sticky_scrollport_size(tree, horizontal, true, cb.width.max(0.0), viewport);
    let port_h = sticky_scrollport_size(tree, vertical, false, cb.height.max(0.0), viewport);
    let [top, right, bottom, left] = inset;
    Some([
        resolve_sticky_inset(top, port_h),
        resolve_sticky_inset(right, port_w),
        resolve_sticky_inset(bottom, port_h),
        resolve_sticky_inset(left, port_w),
    ])
}

pub(crate) fn sticky_fragment_for_node(tree: &FragmentTree, node: NodeId) -> Option<FragmentId> {
    if tree.sticky(0).is_none() {
        return None;
    }
    tree.fragments_for_node(node)
        .iter()
        .copied()
        .find(|&id| {
            tree.get(id)
                .is_some_and(|f| matches!(f.payload(), FragmentPayload::Sticky(_)))
        })
        .or_else(|| {
            sticky_nodes(tree)
                .into_iter()
                .find_map(|(id, n)| (n == Some(node)).then_some(id))
        })
}

fn sticky_scrollport_size(
    tree: &FragmentTree,
    container: Option<FragmentId>,
    horizontal: bool,
    fallback: f32,
    viewport: PhysicalSize,
) -> Option<f32> {
    let Some(id) = container else {
        return Some(fallback);
    };
    if tree.root() == Some(id) {
        return Some(if horizontal {
            viewport.width
        } else {
            viewport.height
        });
    }
    let Some(fragment) = tree.get(id) else {
        return Some(fallback);
    };
    if !fragment.clips_overflow() {
        return Some(fallback);
    }
    let border = fragment.border(tree);
    let padding = fragment.padding(tree);
    let size = if horizontal {
        fragment.border_rect.width - border.left - border.right - padding.left - padding.right
    } else {
        fragment.border_rect.height - border.top - border.bottom - padding.top - padding.bottom
    };
    Some(if size > 0.0 { size } else { fallback })
}

pub(crate) fn resolve_sticky_inset(value: LengthPctAuto, basis: Option<f32>) -> Option<f32> {
    let resolved = value.resolve(basis)?;
    resolved.is_finite().then_some(resolved)
}

pub(crate) fn sticky_offset(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> Option<PhysicalPoint> {
    if !is_sticky(tree.get(frag_id)?) {
        return None;
    }
    let (_, offset) = sticky_chain(tree, frag_id, scroll).pop()?;
    Some(offset)
}

pub(super) fn resolve_sticky_offset(
    tree: &FragmentTree,
    frag_id: FragmentId,
    context: StickyContext<'_>,
) -> Option<PhysicalPoint> {
    #[cfg(test)]
    crate::lookup_steps::record();
    let fragment = tree.get(frag_id)?;
    let FragmentPayload::Sticky(index) = fragment.payload() else {
        return None;
    };
    let constraint = tree.sticky(index)?;
    let static_origin = sticky_static_origin(tree, frag_id, context)?;
    let vertical = sticky_axis_container(tree, frag_id, constraint.scroll_container_fragment)?;
    let horizontal = if fragment.is_table_part() {
        vertical
    } else {
        sticky_axis_container(tree, frag_id, constraint.containing_block_fragment)
            .unwrap_or(vertical)
    };
    let (port_y, port_h) = sticky_axis_port(tree, frag_id, vertical, context, false)?;
    let (port_x, port_w) = sticky_axis_port(tree, frag_id, horizontal, context, true)?;
    let cb = sticky_containing_block(tree, frag_id, constraint, context)
        .unwrap_or(constraint.containing_block);
    let dx = axis_shift(
        (
            static_origin.x,
            fragment.border_rect.width,
            constraint.left,
            constraint.right,
        ),
        (port_x, port_x + port_w),
        (cb.x, cb.x + cb.width),
    );
    let dy = axis_shift(
        (
            static_origin.y,
            fragment.border_rect.height,
            constraint.top,
            constraint.bottom,
        ),
        (port_y, port_y + port_h),
        (cb.y, cb.y + cb.height),
    );
    Some(point(dx, dy))
}
pub(crate) fn axis_shift(
    (static_pos, size, start, mut end): (f32, f32, Option<f32>, Option<f32>),
    (port_start, port_end): (f32, f32),
    (cb_start, cb_end): (f32, f32),
) -> f32 {
    if let (Some(s), Some(e)) = (start, end) {
        let port_size = port_end - port_start;
        if port_size - s - e < size {
            end = Some((port_size - s - size).min(e));
        }
    }
    let start_shift = start.map_or(0.0, |s| (port_start + s - static_pos).max(0.0));
    let shift = match start_shift {
        0.0 => end.map_or(0.0, |e| (port_end - e - (static_pos + size)).min(0.0)),
        _ => start_shift,
    };
    shift.clamp(
        (cb_start - static_pos).min(0.0),
        (cb_end - (static_pos + size)).max(0.0),
    )
}
