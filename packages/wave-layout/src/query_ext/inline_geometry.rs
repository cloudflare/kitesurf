// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Viewport rects of text nodes and inline boxes.

use smallvec::SmallVec;
use wave_dom::NodeId;

use crate::fragment::{FragmentTree, LineBox, LineItem};
use crate::geometry::PhysicalRect;
use crate::query::{rect, transform_local_rect, union_rects, ScrollState};

use super::hit_test::fragments_with_lines_for;

fn text_run_rects_for_line(
    tree: &FragmentTree,
    node: NodeId,
    line: &LineBox,
    matrix: [f32; 6],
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
                let local = rect(*x, *y, *width, line.rect.height);
                out.push(transform_local_rect(matrix, local));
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
        let Some(matrix) = crate::query::lines_to_viewport(tree, frag_id, scroll) else {
            continue;
        };
        for line in tree.lines_for(fragment) {
            text_run_rects_for_line(tree, node, line, matrix, &mut rects);
        }
    }
    union_rects(rects.into_iter())
}

fn union_optional(current: Option<PhysicalRect>, next: PhysicalRect) -> Option<PhysicalRect> {
    union_rects(current.into_iter().chain([next]))
}

fn inline_line_rect(tree: &FragmentTree, node: NodeId, line: &LineBox) -> Option<PhysicalRect> {
    let items = tree.line_items(line);
    let mut bounds = None;
    let mut decorations: SmallVec<[(f32, f32); 4]> = SmallVec::new();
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
        let Some(matrix) = crate::query::lines_to_viewport(tree, frag_id, scroll) else {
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
