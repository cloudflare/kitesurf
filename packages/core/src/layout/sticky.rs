// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sticky positioning queries backed by the fragment tree.

use std::collections::{HashMap, HashSet};

use wave_dom::NodeId;
use wave_layout::geometry::PhysicalPoint;

use crate::wave_doc::WaveDoc;

#[derive(Clone, Copy, Default)]
pub(crate) struct PageScroll {
    pub x: f32,
    pub y: f32,
}

/// Sticky node ids in fragment-tree order, with the insets of every sticky fragment.
pub(crate) fn collect_sticky_nodes_and_insets(
    doc: &WaveDoc,
    insets_out: &mut HashMap<NodeId, [Option<f32>; 4]>,
) -> Vec<NodeId> {
    let view = doc.layout.view();
    let mut seen = HashSet::new();
    let mut nodes = Vec::new();
    for (piece, node_id) in view.sticky_nodes() {
        let Some(node_id) = node_id else {
            continue;
        };
        if seen.insert(node_id) {
            nodes.push(node_id);
        }
        let Some(insets) = view.sticky_insets(piece) else {
            continue;
        };
        insets_out.insert(node_id, insets);
    }
    nodes
}

/// Record resolved sticky insets for the listed sticky nodes. Insets do not depend on scroll, and
/// a pin shift can scan every child of its scroller, so only paint and geometry compute those.
pub(crate) fn apply_sticky_offsets(
    doc: &WaveDoc,
    sticky_ids: &[NodeId],
    insets_out: &mut HashMap<NodeId, [Option<f32>; 4]>,
) {
    let view = doc.layout.view();
    for &id in sticky_ids {
        if let Some(insets) = view.sticky_resolved_insets(id) {
            insets_out.insert(id, insets);
        }
    }
}

/// Sticky pin shift for a node under the current scroll state.
pub(crate) fn sticky_shift_for_node(doc: &WaveDoc, node: NodeId) -> PhysicalPoint {
    doc.layout
        .view()
        .sticky_shift_for_node(node, doc.layout.scroll())
}
