// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sticky node queries.

use smallvec::SmallVec;
use wave_dom::NodeId;

use crate::fragment::{FragmentPayload, FragmentTree};
use crate::geometry::PhysicalPoint;
use crate::query::{sticky_fragment_for_node, sticky_offset, ScrollState};
use crate::FragmentId;

use super::hit_test::walk_fragments;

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
