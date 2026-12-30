// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where a table's parts paint. The CSS 2.2 §17.2.1 fixup's anonymous table
//! for misparented table-internal boxes has no author-set width, so its parts
//! keep the run's sub-pixel position; a real table's parts keep snapped cell
//! edges. https://drafts.csswg.org/css2/#anonymous-boxes

#![cfg(test)]

use crate::wave_doc::WaveDoc;
use crate::DomHandle;
use wave_dom::NodeId;
use wave_layout::box_tree::{BoxKind, BoxTree};
use wave_layout::style_extract::DisplayMode;
use wave_layout::BoxId;

// A 32px "b" advances 19.680002px, so the second column of both fixtures starts
// between two pixels: the first column is that advance, not a snapped width.

/// Two misparented `display: table-cell`s in a block container: the fixup wraps
/// them in one anonymous block-level `display: table`.
const ANONYMOUS: &str = "<!DOCTYPE html><body style='margin:0;font:32px sans-serif'>\
     <div>\
     <span style='display:table-cell'>b</span>\
     <span id='cell' style='display:table-cell'>c</span>\
     </div></body>";

/// The same two cells inside a real block-level table.
const REAL: &str = "<!DOCTYPE html><body style='margin:0;font:32px sans-serif'>\
     <div>\
     <table id='table' style='border-spacing:0'>\
     <tbody><tr>\
     <td style='padding:0;border:0'>b</td>\
     <td id='cell' style='padding:0;border:0'>c</td>\
     </tr></tbody></table></div></body>";

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn query_node(doc: &WaveDoc, selector: &str) -> NodeId {
    doc.query_selector(doc.root(), selector)
        .expect("selector parses")
        .expect("selector matches")
}

fn box_for_node(doc: &WaveDoc, node: NodeId) -> BoxId {
    let tree = doc.layout.fragments();
    let frag_id = *tree
        .fragments_for_node(node)
        .first()
        .expect("node has a fragment");
    tree.get(frag_id).expect("fragment exists").box_id
}

fn table_ancestor(boxes: &BoxTree, start: BoxId) -> Option<BoxId> {
    let mut current = Some(start);
    while let Some(id) = current {
        let node = boxes.get(id)?;
        if node.kind == BoxKind::Table {
            return Some(id);
        }
        current = node.parent;
    }
    None
}

/// Paint x of a node's box. Wave paint reads the fragment's border rect, so
/// this is the same sub-pixel position layout produced.
fn paint_x(doc: &WaveDoc, node: NodeId) -> f32 {
    doc.layout
        .bounding_client_rect(node)
        .expect("node has a box")
        .x
}

/// A value layout leaves between two pixels, so paint's rounded and unrounded
/// locations differ.
fn is_fractional(x: f32) -> bool {
    x.fract() != 0.0
}

#[test]
fn anonymous_block_table_parts_paint_at_the_unrounded_location() {
    let dom = laid_out(ANONYMOUS);
    let doc = dom.doc_for_test().borrow();
    let cell = query_node(&doc, "#cell");
    let cell_box = box_for_node(&doc, cell);
    let boxes = doc.layout.boxes();
    assert_eq!(
        boxes.get(cell_box).map(|node| node.kind),
        Some(BoxKind::TableCell)
    );

    // The fixup's wrapper: the nearest table root above the misparented cell.
    let table = table_ancestor(boxes, cell_box).expect("the run's cell reaches a table root");
    let table_box = boxes.get(table).expect("table box exists");
    assert_eq!(table_box.node_id, None, "the wrapper is not a DOM node");
    assert_eq!(
        boxes.style(table).map(|style| style.display),
        Some(DisplayMode::Table)
    );
    let wrapper = table_box.parent.expect("table is wrapped");
    let wrapper_box = boxes.get(wrapper).expect("wrapper box exists");
    assert_eq!(wrapper_box.kind, BoxKind::AnonymousTableWrapper);
    assert_eq!(wrapper_box.node_id, None, "the wrapper is not a DOM node");
    assert_eq!(
        boxes.style(wrapper).map(|style| style.display),
        Some(DisplayMode::Block),
        "a run in a block container gets a block-level wrapper"
    );

    let paint = paint_x(&doc, cell);
    assert!(
        is_fractional(paint),
        "the fixture's second column starts between pixels: {paint}"
    );
    assert_ne!(
        paint,
        paint.round(),
        "the cell's paint location is snapped: paint {paint}"
    );
}

// A real block-level table must paint its parts at the same sub-pixel
// location as an anonymous one. The CSS2 anonymous-table reftests compare a
// real table against plain text, so snapping only one of the two produces a
// full-width pixel diff; this test is the real-table half of that pair.
#[test]
fn real_block_table_parts_paint_at_the_sub_pixel_location() {
    let dom = laid_out(REAL);
    let doc = dom.doc_for_test().borrow();
    let table_node = query_node(&doc, "#table");
    let table_box = box_for_node(&doc, table_node);
    let boxes = doc.layout.boxes();
    let table = boxes.get(table_box).expect("table box exists");
    assert_eq!(table.kind, BoxKind::Table);
    assert_eq!(
        table.node_id,
        Some(table_node),
        "a real table is a DOM node"
    );

    let cell = query_node(&doc, "#cell");
    let paint = paint_x(&doc, cell);
    assert!(
        is_fractional(paint),
        "the fixture's second column starts between pixels: {paint}"
    );
    assert_ne!(
        paint,
        paint.round(),
        "a real table's cell is snapped: paint {paint}"
    );
}
