// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Border edges and visibility:collapse read from the Stylo computed style.

use super::edges;
use super::model::LayoutEdge;
use crate::box_tree::BoxTree;
use crate::BoxId;
use style::values::computed::{BorderSideWidth, BorderStyle as StyloBorderStyle, Visibility};
use wave_dom::{Document, NodeId};

#[rustfmt::skip]
fn layout_edge_from_computed(width: &BorderSideWidth, style: StyloBorderStyle) -> LayoutEdge {
    if matches!(style, StyloBorderStyle::Hidden) {
        return LayoutEdge { width: 0.0, style_rank: 9, hidden: true };
    }
    let style_rank = match style {
        StyloBorderStyle::Double => 8,
        StyloBorderStyle::Solid => 7,
        StyloBorderStyle::Dashed => 6,
        StyloBorderStyle::Dotted => 5,
        StyloBorderStyle::Ridge => 4,
        StyloBorderStyle::Outset => 3,
        StyloBorderStyle::Groove => 2,
        StyloBorderStyle::Inset => 1,
        _ => 0,
    };
    let width = if style_rank == 0 { 0.0 } else { width.0.to_f32_px().max(0.0) };
    LayoutEdge { width, style_rank, hidden: false }
}
#[rustfmt::skip]
fn layout_edges_from_doc(doc: &Document, node: NodeId) -> Option<[LayoutEdge; 4]> {
    doc.with_computed_style(node, |cv| {
        let b = cv.get_border();
        [
            layout_edge_from_computed(&b.border_top_width, b.border_top_style),
            layout_edge_from_computed(&b.border_right_width, b.border_right_style),
            layout_edge_from_computed(&b.border_bottom_width, b.border_bottom_style),
            layout_edge_from_computed(&b.border_left_width, b.border_left_style),
        ]
    })
}
#[rustfmt::skip]
pub(super) fn box_layout_edges(boxes: &BoxTree, doc: Option<&Document>, id: BoxId) -> [LayoutEdge; 4] {
    if let (Some(doc), Some(node)) = (doc, boxes.get(id).and_then(|n| n.node_id)) {
        if let Some(edges) = layout_edges_from_doc(doc, node) { return edges; }
    }
    boxes.style(id).map_or([LayoutEdge::EMPTY; 4], |style| {
        edges(style.border).map(|width| LayoutEdge {
            width,
            style_rank: if width > 0.0 { 7 } else { 0 },
            hidden: false,
        })
    })
}
#[rustfmt::skip]
pub(super) fn box_visibility_collapse(boxes: &BoxTree, doc: Option<&Document>, id: Option<BoxId>) -> bool {
    let (Some(doc), Some(id)) = (doc, id) else { return false; };
    let Some(node) = boxes.get(id).and_then(|n| n.node_id) else { return false; };
    doc.with_computed_style(node, |cv| {
        matches!(cv.get_inherited_box().visibility, Visibility::Collapse)
    }).unwrap_or(false)
}
