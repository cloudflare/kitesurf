// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sticky positioning queries backed by the fragment tree.

use std::collections::{HashMap, HashSet};

use wave_dom::NodeId;
use wave_layout::geometry::PhysicalPoint;
use wave_layout::query;

use crate::wave_doc::WaveDoc;

#[derive(Clone, Copy, Default)]
pub(crate) struct PageScroll {
    pub x: f32,
    pub y: f32,
}

/// Sticky node ids in fragment-tree order.
pub(crate) fn collect_sticky_nodes(doc: &WaveDoc) -> Vec<NodeId> {
    let mut seen = HashSet::new();
    query::sticky_nodes(doc.layout.fragments())
        .into_iter()
        .filter_map(|(_, node_id)| node_id)
        .filter(|&node_id| seen.insert(node_id))
        .collect()
}

/// Record resolved sticky insets for every sticky fragment in the tree.
pub(crate) fn apply_sticky_positions(
    doc: &WaveDoc,
    insets_out: &mut HashMap<NodeId, [Option<f32>; 4]>,
) {
    let tree = doc.layout.fragments();
    for (_, node_id) in query::sticky_nodes(tree) {
        let Some(node_id) = node_id else {
            continue;
        };
        if let Some(insets) = query::sticky_resolved_insets(tree, node_id) {
            insets_out.insert(node_id, insets);
        }
    }
}

/// Record resolved sticky insets for the listed sticky nodes. Insets do not depend on scroll, and
/// a pin shift can scan every child of its scroller, so only paint and geometry compute those.
pub(crate) fn apply_sticky_offsets(
    doc: &WaveDoc,
    sticky_ids: &[NodeId],
    insets_out: &mut HashMap<NodeId, [Option<f32>; 4]>,
) {
    let tree = doc.layout.fragments();
    for &id in sticky_ids {
        if let Some(insets) = query::sticky_resolved_insets(tree, id) {
            insets_out.insert(id, insets);
        }
    }
}

/// Sticky pin shift for a node under the current scroll state.
pub(crate) fn sticky_shift_for_node(doc: &WaveDoc, node: NodeId) -> PhysicalPoint {
    query::sticky_shift_for_node(doc.layout.fragments(), node, doc.layout.scroll())
}
