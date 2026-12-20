// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Geometry, sticky, scroll, and hit-test queries over the fragment tree.

use std::cmp::Ordering;
use wave_dom::NodeId;
use rustc_hash::FxHashMap;
use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LineItem};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::FragmentId;

#[derive(Clone, Debug, Default)]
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

pub fn absolute_border_rect(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> Option<PhysicalRect> {
    let fragment = tree.get(frag_id)?;
    let mut origin = origin(tree, frag_id, Some(scroll))?;
    let mut current = Some(frag_id);
    while let Some(id) = current {
        let current_fragment = tree.get(id)?;
        if matches!(current_fragment.payload, FragmentPayload::Sticky(_)) {
            let shift = sticky_offset(tree, id, scroll).unwrap_or_default();
            origin.x += shift.x;
            origin.y += shift.y;
        }
        current = current_fragment.parent;
    }
    let border = fragment.border_rect;
    Some(rect(origin.x, origin.y, border.width, border.height))
}

pub fn compute_sticky_offset(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> PhysicalPoint {
    sticky_offset(tree, frag_id, scroll).unwrap_or_default()
}

pub fn bounding_client_rect(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> Option<PhysicalRect> {
    let mut rects = tree
        .fragments_for_node(node)
        .iter()
        .filter_map(|&frag_id| absolute_border_rect(tree, frag_id, scroll));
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

pub fn client_rects(tree: &FragmentTree, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
    let mut rects: Vec<PhysicalRect> = tree
        .fragments_for_node(node)
        .iter()
        .filter_map(|&frag_id| absolute_border_rect(tree, frag_id, scroll))
        .collect();
    let Some(root) = tree.root() else {
        return rects;
    };
    let mut stack = vec![root];
    while let Some(frag_id) = stack.pop() {
        let Some(fragment) = tree.get(frag_id) else {
            continue;
        };
        if let Some(rect) = absolute_border_rect(tree, frag_id, scroll) {
            push_decoration_rects(tree, fragment, point(rect.x, rect.y), node, &mut rects);
        }
        stack.extend(tree.children(frag_id));
    }
    rects
}

pub fn offset_metrics(tree: &FragmentTree, node: NodeId) -> Option<OffsetMetrics> {
    let &first = tree.fragments_for_node(node).first()?;
    let scroll = ScrollState::default();
    let bounds = bounding_client_rect(tree, node, &scroll)?;
    let mut reference = tree.get(first)?.parent;
    while let Some(id) = reference {
        let fragment = tree.get(id)?;
        if fragment.is_positioned {
            break;
        }
        reference = fragment.parent;
    }
    let reference = reference.or(tree.root()).unwrap_or(first);
    let reference_rect = absolute_border_rect(tree, reference, &scroll)?;
    Some(OffsetMetrics {
        offset_left: bounds.x - reference_rect.x,
        offset_top: bounds.y - reference_rect.y,
        offset_width: bounds.width,
        offset_height: bounds.height,
        offset_parent: tree.get(reference).and_then(|fragment| fragment.node_id),
    })
}

pub fn scroll_metrics(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> Option<ScrollMetrics> {
    let &frag_id = tree.fragments_for_node(node).first()?;
    let fragment = tree.get(frag_id)?;
    let border = fragment.border;
    let client_width = (fragment.border_rect.width - border.left - border.right).max(0.0);
    let client_height = (fragment.border_rect.height - border.top - border.bottom).max(0.0);
    let offset = scroll.get(frag_id);
    Some(ScrollMetrics {
        client_width,
        client_height,
        scroll_width: fragment.scroll_overflow.width.max(client_width),
        scroll_height: fragment.scroll_overflow.height.max(client_height),
        scroll_left: offset.x,
        scroll_top: offset.y,
    })
}

struct HitContext<'a>(&'a FragmentTree, PhysicalPoint, &'a ScrollState);

pub fn hit_test(
    tree: &FragmentTree,
    point: PhysicalPoint,
    scroll: &ScrollState,
) -> Option<HitTestResult> {
    let root = tree.root()?;
    let ctx = HitContext(tree, point, scroll);
    hit_fragment(&ctx, root, None)
}

fn hit_fragment(
    ctx: &HitContext<'_>,
    frag_id: FragmentId,
    clip: Option<PhysicalRect>,
) -> Option<HitTestResult> {
    let HitContext(tree, hit_point, scroll) = *ctx;
    if clip.is_some_and(|r| !rect_contains(r, hit_point)) {
        return None;
    }
    let fragment = tree.get(frag_id)?;
    let self_rect = absolute_border_rect(tree, frag_id, scroll)?;
    let origin = point(self_rect.x, self_rect.y);
    let child_clip = if fragment.clips_overflow {
        let padding = fragment.padding_rect();
        let padding_rect = rect(
            origin.x + padding.x - fragment.border_rect.x,
            origin.y + padding.y - fragment.border_rect.y,
            padding.width,
            padding.height,
        );
        Some(clip.map_or(padding_rect, |outer| intersect_rect(outer, padding_rect)))
    } else {
        clip
    };
    for child_id in ordered_children(tree, frag_id) {
        if let Some(hit) = hit_fragment(ctx, child_id, child_clip) {
            return Some(hit);
        }
    }
    if rect_contains(self_rect, hit_point) {
        return Some(HitTestResult {
            fragment_id: frag_id,
            node_id: fragment.node_id,
        });
    }
    None
}
fn ordered_children(tree: &FragmentTree, parent: FragmentId) -> Vec<FragmentId> {
    let mut children: Vec<FragmentId> = tree.children(parent).collect();
    children.sort_by_key(|&id| {
        let Some(fragment) = tree.get(id) else {
            return (0, 0);
        };
        let z = fragment.z_index.unwrap_or(0);
        let group = match z.cmp(&0) {
            Ordering::Less => 0,
            Ordering::Greater => 3,
            Ordering::Equal if fragment.is_positioned || fragment.z_index == Some(0) => 2,
            Ordering::Equal => 1,
        };
        (group, if matches!(group, 0 | 3) { z } else { 0 })
    });
    children.reverse();
    children
}
fn origin(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
) -> Option<PhysicalPoint> {
    let mut origin = point(0.0, 0.0);
    let mut current = Some(frag_id);
    while let Some(id) = current {
        let fragment = tree.get(id)?;
        origin.x += fragment.border_rect.x;
        origin.y += fragment.border_rect.y;
        current = fragment.parent;
        if let (Some(scroll), Some(parent_id)) = (scroll, current) {
            let parent = tree.get(parent_id)?;
            if parent.clips_overflow {
                let offset = scroll.get(parent_id);
                origin.x -= offset.x;
                origin.y -= offset.y;
            }
        }
    }
    Some(origin)
}
fn sticky_offset(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> Option<PhysicalPoint> {
    let fragment = tree.get(frag_id)?;
    let FragmentPayload::Sticky(index) = fragment.payload else {
        return None;
    };
    let constraint = tree.sticky(index)?;
    let static_origin = origin(tree, frag_id, None)?;
    let container = constraint
        .scroll_container_fragment
        .or_else(|| tree.root())?;
    let frame = tree.get(container)?;
    let base = origin(tree, container, None)?;
    let offset = scroll.get(container);
    let port_x = base.x + frame.border.left + offset.x;
    let port_y = base.y + frame.border.top + offset.y;
    let port_w = (frame.border_rect.width - frame.border.left - frame.border.right).max(0.0);
    let port_h = (frame.border_rect.height - frame.border.top - frame.border.bottom).max(0.0);
    let cb = constraint.containing_block;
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
fn axis_shift(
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
fn push_decoration_rects(
    tree: &FragmentTree,
    fragment: &Fragment,
    origin: PhysicalPoint,
    node: NodeId,
    out: &mut Vec<PhysicalRect>,
) {
    for item in tree
        .lines_for(fragment)
        .iter()
        .flat_map(|line| tree.line_items(line))
    {
        if let LineItem::InlineBoxDecoration {
            node_id: Some(id),
            rect: r,
            ..
        } = item
        {
            if *id == node {
                out.push(rect(origin.x + r.x, origin.y + r.y, r.width, r.height));
            }
        }
    }
}
fn intersect_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}
fn rect_contains(rect: PhysicalRect, point: PhysicalPoint) -> bool {
    let inside_x = point.x >= rect.x && point.x < rect.x + rect.width;
    let inside_y = point.y >= rect.y && point.y < rect.y + rect.height;
    inside_x && inside_y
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
#[cfg(test)]
mod tests {
    use super::*;
    use crate::fragment::{Fragment, FragmentTree, StickyConstraint};
    use crate::geometry::PhysicalRect;
    use crate::{BoxId, FragmentId};
    use wave_dom::NodeId;

    fn node(index: u32) -> NodeId {
        NodeId::from_index(index).expect("node id")
    }
    fn fragment(node_index: Option<u32>, border_rect: PhysicalRect) -> Fragment {
        Fragment {
            box_id: BoxId::from_index(0).expect("box id"),
            node_id: node_index.map(node),
            border_rect,
            padding: Default::default(),
            border: Default::default(),
            margin: Default::default(),
            ink_overflow: PhysicalRect::default(),
            scroll_overflow: Default::default(),
            first_baseline: None,
            last_baseline: None,
            first_child: None,
            last_child: None,
            next_sibling: None,
            parent: None,
            z_index: None,
            is_stacking_context: false,
            is_positioned: false,
            is_float: false,
            clips_overflow: false,
            payload: FragmentPayload::None,
        }
    }
    fn add(tree: &mut FragmentTree, node_index: Option<u32>, r: PhysicalRect) -> FragmentId {
        tree.alloc_fragment(fragment(node_index, r))
    }
    fn edit(tree: &mut FragmentTree, id: FragmentId) -> &mut Fragment {
        tree.get_mut(id).expect("fragment")
    }

    #[test]
    fn absolute_rect_sums_parents_and_subtracts_clipped_scroll() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 500.0, 500.0));
        let scroller = add(&mut tree, Some(1), rect(10.0, 20.0, 300.0, 200.0));
        edit(&mut tree, scroller).clips_overflow = true;
        let child = add(&mut tree, Some(2), rect(5.0, 7.0, 50.0, 40.0));
        tree.append_child(root, scroller);
        tree.append_child(scroller, child);
        tree.set_root(root);
        let mut scroll = ScrollState::default();
        scroll.set(scroller, point(15.0, 30.0));
        let abs = |id| absolute_border_rect(&tree, id, &scroll);
        assert_eq!(abs(scroller), Some(rect(10.0, 20.0, 300.0, 200.0)));
        assert_eq!(abs(child), Some(rect(0.0, -3.0, 50.0, 40.0)));
    }

    #[test]
    fn sticky_offset_pins_and_clamps_to_containing_block() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
        let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
        edit(&mut tree, scroller).clips_overflow = true;
        let index = tree.push_sticky(StickyConstraint {
            top: Some(10.0),
            containing_block: rect(0.0, 0.0, 300.0, 200.0),
            scroll_container_fragment: Some(scroller),
            ..Default::default()
        });
        let sticky = add(&mut tree, Some(2), rect(0.0, 50.0, 100.0, 40.0));
        edit(&mut tree, sticky).payload = FragmentPayload::Sticky(index);
        tree.append_child(root, scroller);
        tree.append_child(scroller, sticky);
        tree.set_root(root);
        let mut scroll = ScrollState::default();
        let offset = |s: &ScrollState| compute_sticky_offset(&tree, sticky, s);
        let abs = |s: &ScrollState| absolute_border_rect(&tree, sticky, s);
        assert_eq!(offset(&scroll), point(0.0, 0.0));
        scroll.set(scroller, point(0.0, 100.0));
        assert_eq!(offset(&scroll), point(0.0, 60.0));
        assert_eq!(abs(&scroll), Some(rect(0.0, 10.0, 100.0, 40.0)));
        scroll.set(scroller, point(0.0, 200.0));
        assert_eq!(offset(&scroll), point(0.0, 110.0));
    }

    #[test]
    fn client_rects_union_fragments() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 200.0, 200.0));
        let first = add(&mut tree, Some(5), rect(10.0, 20.0, 30.0, 40.0));
        let second = add(&mut tree, Some(5), rect(60.0, 20.0, 30.0, 40.0));
        tree.append_child(root, first);
        tree.append_child(root, second);
        tree.set_root(root);
        let scroll = ScrollState::default();
        let bounds = bounding_client_rect(&tree, node(5), &scroll);
        assert_eq!(bounds, Some(rect(10.0, 20.0, 80.0, 40.0)));
        let rects = client_rects(&tree, node(5), &scroll);
        assert_eq!(
            rects,
            vec![rect(10.0, 20.0, 30.0, 40.0), rect(60.0, 20.0, 30.0, 40.0),]
        );
    }

    #[test]
    fn offset_and_scroll_metrics_read_fragment_geometry() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
        let parent = add(&mut tree, Some(1), rect(20.0, 30.0, 200.0, 100.0));
        let parent_fragment = edit(&mut tree, parent);
        parent_fragment.is_positioned = true;
        parent_fragment.border.top = 3.0;
        parent_fragment.border.right = 2.0;
        parent_fragment.border.bottom = 3.0;
        parent_fragment.border.left = 2.0;
        parent_fragment.scroll_overflow.width = 500.0;
        parent_fragment.scroll_overflow.height = 400.0;
        let child = add(&mut tree, Some(2), rect(5.0, 7.0, 50.0, 40.0));
        tree.append_child(root, parent);
        tree.append_child(parent, child);
        tree.set_root(root);
        let metrics = offset_metrics(&tree, node(2)).expect("offset metrics");
        assert_eq!(metrics.offset_left, 5.0);
        assert_eq!(metrics.offset_top, 7.0);
        assert_eq!(metrics.offset_width, 50.0);
        assert_eq!(metrics.offset_height, 40.0);
        assert_eq!(metrics.offset_parent, Some(node(1)));
        let mut scroll = ScrollState::default();
        scroll.set(parent, point(12.0, 34.0));
        let metrics = scroll_metrics(&tree, node(1), &scroll).expect("scroll metrics");
        assert_eq!(metrics.client_width, 196.0);
        assert_eq!(metrics.client_height, 94.0);
        assert_eq!(metrics.scroll_width, 500.0);
        assert_eq!(metrics.scroll_height, 400.0);
        assert_eq!(metrics.scroll_left, 12.0);
        assert_eq!(metrics.scroll_top, 34.0);
    }

    #[test]
    fn hit_test_follows_stacking_order_and_reverse_tree_order() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let flow_a = add(&mut tree, Some(1), rect(0.0, 0.0, 80.0, 80.0));
        let positive = add(&mut tree, Some(2), rect(0.0, 0.0, 10.0, 10.0));
        edit(&mut tree, positive).is_positioned = true;
        edit(&mut tree, positive).z_index = Some(5);
        let flow_b = add(&mut tree, Some(3), rect(0.0, 0.0, 70.0, 70.0));
        let negative = add(&mut tree, Some(4), rect(0.0, 0.0, 90.0, 90.0));
        edit(&mut tree, negative).z_index = Some(-1);
        let positioned = add(&mut tree, Some(5), rect(0.0, 0.0, 60.0, 60.0));
        edit(&mut tree, positioned).is_positioned = true;
        for child in [flow_a, positive, flow_b, negative, positioned] {
            tree.append_child(root, child);
        }
        tree.set_root(root);
        let scroll = ScrollState::default();
        let hit = |x: f32, y: f32| hit_test(&tree, point(x, y), &scroll).map(|r| r.node_id);
        assert_eq!(hit(5.0, 5.0), Some(Some(node(2))));
        assert_eq!(hit(15.0, 15.0), Some(Some(node(5))));
        assert_eq!(hit(65.0, 65.0), Some(Some(node(3))));
        assert_eq!(hit(75.0, 75.0), Some(Some(node(1))));
        assert_eq!(hit(85.0, 85.0), Some(Some(node(4))));
        assert_eq!(hit(95.0, 95.0), Some(Some(node(0))));
    }

    #[test]
    fn hit_test_respects_overflow_clips() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let clipper = add(&mut tree, Some(1), rect(10.0, 10.0, 20.0, 20.0));
        edit(&mut tree, clipper).clips_overflow = true;
        let child = add(&mut tree, Some(2), rect(0.0, 0.0, 50.0, 50.0));
        tree.append_child(root, clipper);
        tree.append_child(clipper, child);
        tree.set_root(root);
        let scroll = ScrollState::default();
        let hit = |x: f32, y: f32| hit_test(&tree, point(x, y), &scroll).map(|r| r.node_id);
        assert_eq!(hit(20.0, 20.0), Some(Some(node(2))));
        assert_eq!(hit(40.0, 40.0), Some(Some(node(0))));
    }
}
