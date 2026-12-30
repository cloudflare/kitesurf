// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The rect lists of `Element.getClientRects` and `Range.getClientRects`. A range is read in one
//! call, since its nodes can be a whole page and each call from a page costs more than a rect.

use std::ops::Range;

use rustc_hash::FxHashSet;

use wasm_bindgen::prelude::*;
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::geometry::PhysicalPoint as Point;

use crate::layout::geometry::{
    bounding_rect_for_node, client_rects, ensure_node_inline_shaped, is_br_element,
    rect_from_viewport, with_layout_doc, Rect,
};
use crate::layout::scroll::page_scroll;
use crate::wave_doc::WaveDoc;
use crate::DomHandle;

/// One end of a range: a node, and an offset in its text or its children.
/// Text offsets are in UTF-16 code units, as the DOM has them.
pub(crate) type Boundary = (NodeId, usize);

/// One rect for each box of `node`, and none if it has no box.
/// The bounding rect knows the boxes that are not fragments, such as those in an SVG.
pub(crate) fn element_rects(doc: &mut WaveDoc, node: NodeId) -> Vec<Rect> {
    ensure_node_inline_shaped(doc, node);
    let has_fragments = doc.layout.with_view(&doc.dom, |view| {
        view.has_split_parts(node) || view.first_piece(node).is_some()
    });
    if has_fragments && !is_br_element(&doc.dom, node) {
        let rects = client_rects(doc, node);
        if !rects.is_empty() {
            return rects;
        }
    }
    let bounds = bounding_rect_for_node(doc, node);
    bounds.has_box.map(|_| bounds).into_iter().collect()
}

fn text_rects(doc: &mut WaveDoc, node: NodeId, offsets: Range<usize>, page: Point) -> Vec<Rect> {
    // The text of an SVG is drawn from its snapshot and has no lines to measure.
    // Its element has the only rect that is known.
    let parent = doc.dom.links(node).and_then(|links| links.parent);
    let is_svg = |&id: &NodeId| doc.dom.element(id).is_some_and(|el| el.ns().is_svg());
    if let Some(parent) = parent.filter(is_svg) {
        return element_rects(doc, parent);
    }
    ensure_node_inline_shaped(doc, node);
    let rects = doc.layout.text_rects(&doc.dom, &doc.text, node, offsets);
    let rects = rects.into_iter();
    rects.map(|rect| rect_from_viewport(rect, page)).collect()
}

fn next_after(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut current = node;
    loop {
        let links = doc.links(current)?;
        if links.next_sibling.is_some() {
            return links.next_sibling;
        }
        current = links.parent?;
    }
}

fn is_text(doc: &Document, node: NodeId) -> bool {
    doc.links(node)
        .is_some_and(|links| links.kind == NodeKind::Text)
}

/// The first node in tree order that begins after `boundary`.
/// Text that the boundary is in begins before it, so this is not that text.
fn node_after(doc: &Document, (node, offset): Boundary) -> Option<NodeId> {
    let child = doc.children(node).into_iter().nth(offset);
    child.or_else(|| next_after(doc, node))
}

fn with_ancestors(doc: &Document, node: NodeId) -> FxHashSet<NodeId> {
    let parent = |&node: &NodeId| doc.links(node)?.parent;
    std::iter::successors(Some(node), parent).collect()
}

/// The rects of the elements in a range whose parent is not in it, and of the text in it.
/// Nodes outside the document have no layout, so a range there finds none by itself.
pub(crate) fn range_rects(doc: &mut WaveDoc, start: Boundary, end: Boundary) -> Vec<Rect> {
    let mut rects = Vec::new();
    let page = page_scroll(doc);
    let past = node_after(doc, end);
    let mut current = if is_text(doc, start.0) {
        Some(start.0)
    } else {
        node_after(doc, start)
    };
    let cut_by_end = with_ancestors(doc, end.0);
    let (mut in_selected, mut selected_end) = (false, None);
    while let Some(node) = current.filter(|_| current != past) {
        in_selected &= current != selected_end;
        let is_element = doc.element(node).is_some();
        if is_text(doc, node) {
            let from = if node == start.0 { start.1 } else { 0 };
            let to = if node == end.0 { end.1 } else { usize::MAX };
            rects.extend(text_rects(doc, node, from..to, page));
        } else if is_element && !in_selected && !cut_by_end.contains(&node) {
            rects.extend(element_rects(doc, node));
            in_selected = true;
            selected_end = next_after(doc, node);
        }
        current = doc
            .links(node)
            .and_then(|links| links.first_child())
            .or_else(|| next_after(doc, node));
    }
    rects
}

#[wasm_bindgen]
impl DomHandle {
    /// `x, y, width, height` in document coordinates for each rect of `Element.getClientRects`,
    /// or `undefined` if there is no layout to read.
    #[wasm_bindgen(js_name = "clientRects")]
    pub fn client_rects(&self, node_id: u32) -> Option<Vec<f32>> {
        let node = self.resolve_node_id(node_id);
        self.materialize_skipped_ancestors(node);
        self.read_rects(|_, doc| node.map_or_else(Vec::new, |node| element_rects(doc, node)))
    }

    /// `x, y, width, height` in document coordinates for each rect of `Range.getClientRects`,
    /// or `undefined` if there is no layout to read.
    #[wasm_bindgen(js_name = "rangeRects")]
    pub fn range_rects(
        &self,
        start_id: u32,
        start_offset: u32,
        end_id: u32,
        end_offset: u32,
    ) -> Option<Vec<f32>> {
        let start = self.resolve_node_id(start_id);
        let end = self.resolve_node_id(end_id);
        self.materialize_skipped_ancestors(start);
        self.materialize_skipped_ancestors(end);
        self.read_rects(|_, doc| {
            start.zip(end).map_or_else(Vec::new, |(start, end)| {
                let start = (start, start_offset as usize);
                range_rects(doc, start, (end, end_offset as usize))
            })
        })
    }
}

impl DomHandle {
    fn read_rects(&self, read: impl FnOnce(&Self, &mut WaveDoc) -> Vec<Rect>) -> Option<Vec<f32>> {
        let rects = with_layout_doc(self, read)?;
        let numbers = rects.iter().flat_map(|r| [r.x, r.y, r.width, r.height]);
        Some(numbers.collect())
    }
}
