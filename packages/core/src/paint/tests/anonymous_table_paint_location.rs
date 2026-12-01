// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where a table's parts paint. The CSS 2.2 §17.2.1 fixup's anonymous table
//! for misparented table-internal boxes has no author-set width, so its parts
//! keep the run's sub-pixel position; a real table's parts keep snapped cell
//! edges. https://drafts.csswg.org/css2/#anonymous-boxes

#![cfg(test)]

use crate::{DomHandle, test_support::query_selector_id};
use style::values::specified::box_::{DisplayInside, DisplayOutside};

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

/// `(paint, rounded, unrounded)` x of a node's box.
fn x_locations(node: &blitz_dom::Node, round_grid: (f32, f32)) -> (f32, f32, f32) {
    (
        node.paint_location(round_grid).x,
        node.final_layout().location.x,
        node.unrounded_layout().location.x,
    )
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
    let round_grid = doc.round_grid();
    let cell = doc
        .get_node(crate::blitz_node_id(query_selector_id(&dom, "#cell")))
        .expect("the cell exists");

    // The fixup's wrapper: the nearest table root above the misparented cell.
    let mut table = cell;
    while !table.flags.is_table_root() {
        table = table
            .layout_parent_id()
            .and_then(|id| doc.get_node(id))
            .expect("the run's cell reaches a table root");
    }
    assert!(table.is_anonymous(), "the wrapper is not a DOM node");
    let display = table.display_constructed_as();
    assert_eq!(
        display.outside(),
        DisplayOutside::Block,
        "a run in a block container gets a block-level wrapper"
    );
    assert_eq!(display.inside(), DisplayInside::Table);

    let (paint, rounded, unrounded) = x_locations(cell, round_grid);
    assert!(
        is_fractional(unrounded),
        "the fixture's second column starts between pixels: {unrounded}"
    );
    assert_eq!(
        paint, unrounded,
        "the cell paints where the run put it: paint {paint} rounded {rounded}"
    );
    assert_ne!(
        paint, rounded,
        "the cell's paint location is not snapped: paint {paint} rounded {rounded}"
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
    let round_grid = doc.round_grid();
    let table = doc
        .get_node(crate::blitz_node_id(query_selector_id(&dom, "#table")))
        .expect("the table exists");
    assert!(!table.is_anonymous(), "a real table is a DOM node");

    let cell = doc
        .get_node(crate::blitz_node_id(query_selector_id(&dom, "#cell")))
        .expect("the cell exists");
    let (paint, rounded, unrounded) = x_locations(cell, round_grid);
    assert!(
        is_fractional(unrounded),
        "the fixture's second column starts between pixels: {unrounded}"
    );
    assert_eq!(
        paint, unrounded,
        "a real table's cell paints where the run put it: paint {paint} rounded {rounded}"
    );
    assert_ne!(
        paint, rounded,
        "a real table's cell is not snapped: paint {paint} rounded {rounded}"
    );
}
