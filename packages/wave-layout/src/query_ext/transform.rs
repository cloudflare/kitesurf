// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document-space positions and composed transforms of fragments.

use wave_dom::NodeId;

use crate::fragment::{Fragment, FragmentTree};
use crate::geometry::PhysicalPoint;
use crate::query::{fragment_to_viewport, origin, raw_fragment_to_viewport, ScrollState, IDENTITY};
use crate::FragmentId;

use super::hit_test::walk_fragments;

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
