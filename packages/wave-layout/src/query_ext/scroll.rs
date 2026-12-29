// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Scroll overflow excess of a node.

use wave_dom::NodeId;

use crate::fragment::FragmentTree;
use crate::FragmentId;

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
