// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ResizeObserver boxes of a node.

use wave_dom::NodeId;

use crate::fragment::FragmentTree;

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
