// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS 2.2 §17.2.1 anonymous table fixup: a run of misparented table-internal
//! boxes gets one wrapper, and a run inside an inline formatting context gets
//! an inline-table wrapper that collapses the whitespace between its members.
//! https://drafts.csswg.org/css2/#anonymous-boxes

#![cfg(test)]

use crate::{DomHandle, test_support::query_selector_id};

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_bounding_rect(query_selector_id(dom, selector))
}

#[test]
fn a_cell_and_a_caption_in_one_div_share_one_anonymous_table() {
    let dom = laid_out(
        "<!DOCTYPE html><body style='margin:0'><div id='d'>\
         <p id='cell' style='display:table-cell'>A</p>\
         <p id='caption' style='display:table-caption'>C</p>\
         </div>",
    );

    let cell = query_selector_id(&dom, "#cell");
    let caption = query_selector_id(&dom, "#caption");
    let doc = dom.doc.borrow();
    let cell_parent = doc
        .get_node(dom.resolve_node_id(cell).unwrap())
        .unwrap()
        .layout_parent_id()
        .expect("the cell is laid out inside a wrapper");
    let caption_parent = doc
        .get_node(dom.resolve_node_id(caption).unwrap())
        .unwrap()
        .layout_parent_id()
        .expect("the caption is laid out inside a wrapper");

    assert_eq!(
        cell_parent, caption_parent,
        "the cell and caption must share one anonymous table, not get one each"
    );

    let wrapper = doc.get_node(cell_parent).unwrap();
    assert!(wrapper.is_anonymous(), "the wrapper is not a DOM node");
    let display = wrapper.display_constructed_as();
    assert_eq!(
        display.inside(),
        ::style::values::specified::box_::DisplayInside::Table
    );
}

#[test]
fn table_cells_in_an_inline_span_become_one_inline_table() {
    // Mirrors table-anonymous-objects-167.xht: "a bc d" on one line, with the
    // space between the two misparented cells collapsed away.
    let dom = laid_out(
        "<!DOCTYPE html><body style='margin:0;font:16px/20px sans-serif'>\
         <div id='d'><span id='s'><span id='a'>a</span> \
         <span id='b' style='display:table-cell'>b</span> \
         <span id='c' style='display:table-cell'>c</span> \
         <span id='after'>d</span></span></div>",
    );

    let a = rect(&dom, "#a");
    let b = rect(&dom, "#b");
    let c = rect(&dom, "#c");
    let after = rect(&dom, "#after");

    assert!(
        (b.1 - c.1).abs() < 0.5,
        "the two cells share a line: b {b:?} c {c:?}"
    );
    assert!(
        (c.0 - (b.0 + b.2)).abs() < 0.5,
        "no space between the run's cells: b {b:?} c {c:?}"
    );
    assert!(
        a.0 + a.2 <= b.0,
        "the space before the run survives: a {a:?} b {b:?}"
    );
    assert!(
        after.0 >= c.0 + c.2,
        "the space after the run survives: c {c:?} after {after:?}"
    );

    let span = rect(&dom, "#s");
    assert!(
        span.3 <= 24.0,
        "the run stays inline on one line, got {span:?}"
    );

    // Only the whitespace between the two cells is dropped: the spaces before
    // the run and after it still lay out.
    let span_id = query_selector_id(&dom, "#s");
    let children = dom.child_ids(span_id);
    let (before_run, between_cells, after_run) = (
        dom.test_bounding_rect(children[1]),
        dom.test_bounding_rect(children[3]),
        dom.test_bounding_rect(children[5]),
    );
    assert!(before_run.2 > 0.0, "the space before the run is laid out");
    assert_eq!(
        between_cells,
        (0.0, 0.0, 0.0, 0.0),
        "the separator between the cells must not be laid out"
    );
    assert!(after_run.2 > 0.0, "the space after the run is laid out");
}

// Negative control: ordinary inline boxes keep the collapsible whitespace
// between them. Only table-internal runs collapse their separators.
#[test]
fn normal_inline_spans_keep_the_space_between_them() {
    let dom = laid_out(
        "<!DOCTYPE html><body style='margin:0;font:16px/20px sans-serif'>\
         <div id='d'><span id='s'><span id='a'>a</span> \
         <span id='b'>b</span> \
         <span id='c'>c</span> \
         <span id='after'>d</span></span></div>",
    );

    let b = rect(&dom, "#b");
    let c = rect(&dom, "#c");
    assert!(
        c.0 - (b.0 + b.2) > 1.0,
        "the space between ordinary inline boxes survives: b {b:?} c {c:?}"
    );
}
