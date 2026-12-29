// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Margin struts, quirky cell end margins and content alignment for block boxes.

use super::edges::resolve_edges;
use super::layout::establishes_bfc_ctx;
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::MarginStrut;
use crate::fc::{is_out_of_flow, LayoutCtx};
use crate::geometry::{Direction, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle, FloatSide};
use crate::BoxId;
use wave_dom::{Document, NodeId};

pub(super) fn append_start_margin(
    strut: &mut MarginStrut,
    doc: Option<&Document>,
    node: Option<NodeId>,
    margin: f32,
) {
    if strut.ignores_quirky
        && node.is_some_and(|node| doc.is_some_and(|doc| doc.has_default_margin(node, false)))
    {
        strut.append_quirky(margin);
    } else {
        strut.append(margin);
    }
}

pub(super) fn append_end_margin(
    strut: &mut MarginStrut,
    doc: Option<&Document>,
    node: Option<NodeId>,
    margin: f32,
) {
    if strut.ignores_quirky
        && node.is_some_and(|node| doc.is_some_and(|doc| doc.has_default_margin(node, true)))
    {
        strut.append_quirky(margin);
    } else {
        strut.append(margin);
    }
}

fn last_in_flow_child(boxes: &BoxTree, box_id: BoxId) -> Option<BoxId> {
    let mut last = None;
    let mut child = boxes.get(box_id).and_then(|node| node.first_child);
    while let Some(id) = child {
        let Some(node) = boxes.get(id) else { break };
        let style = boxes.style_by_id(node.style_id);
        if !is_out_of_flow(style) && style.float == FloatSide::None && !node.is_outside_marker() {
            last = Some(id);
        }
        child = node.next_sibling;
    }
    last
}

pub(super) fn quirky_cell_end(
    ctx: &LayoutCtx<'_>,
    boxes: &BoxTree,
    cell: BoxId,
    basis: f32,
    mode: WritingMode,
    dir: Direction,
) -> MarginStrut {
    let mut strut = MarginStrut::default();
    strut.ignores_quirky = true;
    let doc = ctx.doc;
    let mut current = last_in_flow_child(boxes, cell);
    while let Some(box_id) = current {
        let Some(node) = boxes.get(box_id) else { break };
        let style = boxes.style_by_id(node.style_id);
        let edges = resolve_edges(style, basis, mode, dir);
        append_end_margin(
            &mut strut,
            doc,
            node.node_id,
            edges.logical.margin.block_end.unwrap_or(0.0),
        );
        let block_style = if mode.is_vertical() {
            style.width
        } else {
            style.height
        };
        let open_bottom = matches!(node.kind, BoxKind::Block | BoxKind::AnonymousBlock)
            && edges.logical.border.block_end == 0.0
            && edges.logical.padding.block_end == 0.0
            && block_style.is_auto_sizing()
            && !establishes_bfc_ctx(ctx, box_id, style, style.is_multicol());
        if !open_bottom {
            break;
        }
        current = last_in_flow_child(boxes, box_id);
    }
    strut
}

pub(crate) fn align_content_shift(style: &BoxStyle, free: f32) -> f32 {
    let free = if style.align_content_unsafe() {
        free
    } else {
        free.max(0.0)
    };
    match style.align_content() {
        AlignValue::Center | AlignValue::SpaceAround | AlignValue::SpaceEvenly => free * 0.5,
        AlignValue::End | AlignValue::FlexEnd | AlignValue::SelfEnd => free,
        _ => 0.0,
    }
}
