// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSOM View table client and scroll boxes.

#![cfg(test)]

use crate::DomHandle;
use crate::test_support::query_selector_id;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn scroll_info(dom: &DomHandle, selector: &str) -> crate::layout::scroll::ScrollInfo {
    dom.read_scroll_info(query_selector_id(dom, selector))
        .unwrap_or_else(|| panic!("{selector} has scroll info"))
}

#[test]
fn a_non_table_box_excludes_its_border_from_the_client_box() {
    let dom = laid_out(
        r#"<!DOCTYPE html><body style="margin:0">
        <div id="t" style="width:20px;height:30px;border:5px solid"></div></body>"#,
    );
    let info = scroll_info(&dom, "#t");
    assert_eq!((info.client_width, info.client_height), (20.0, 30.0));
    assert_eq!((info.client_left, info.client_top), (5.0, 5.0));
    assert_eq!((info.scroll_width, info.scroll_height), (0.0, 0.0));
}

#[test]
fn a_table_client_box_includes_its_caption_and_excludes_its_border() {
    let dom = laid_out(
        r#"<!DOCTYPE html><body style="margin:0">
        <table id="t" style="width:20px;height:30px">
          <caption style="width:40px;height:20px"></caption>
        </table></body>"#,
    );
    let info = scroll_info(&dom, "#t");
    assert_eq!((info.client_width, info.client_height), (40.0, 50.0));
    assert_eq!((info.client_left, info.client_top), (0.0, 0.0));
    // `scrollWidth`/`scrollHeight` are the excess over the client box, which
    // `Element.scrollWidth` adds back to `clientWidth`; the wrapper already
    // contains the caption, so nothing overflows.
    assert_eq!((info.scroll_width, info.scroll_height), (0.0, 0.0));
}

#[test]
fn a_caption_only_table_uses_the_caption_box() {
    let dom = laid_out(
        r#"<!DOCTYPE html><body style="margin:0">
        <table id="t"><caption style="width:40px;height:50px"></caption></table></body>"#,
    );
    let info = scroll_info(&dom, "#t");
    assert_eq!((info.client_width, info.client_height), (40.0, 50.0));
    assert_eq!((info.scroll_width, info.scroll_height), (0.0, 0.0));
}

#[test]
fn a_content_box_table_includes_padding_and_border_in_its_client_box() {
    let dom = laid_out(
        r#"<!DOCTYPE html><body style="margin:0">
        <table id="t" style="width:20px;height:30px;padding:1px 2px 3px 4px;
               border-width:1px 2px 3px 4px;border-style:solid;
               border-collapse:separate;box-sizing:content-box"></table></body>"#,
    );
    let info = scroll_info(&dom, "#t");
    // CSSOM View's table client box is the wrapper's border box: the 20x30
    // content plus padding (4+2, 1+3) and border (4+2, 1+3).
    assert_eq!((info.client_width, info.client_height), (32.0, 38.0));
    assert_eq!((info.client_left, info.client_top), (0.0, 0.0));
    assert_eq!((info.scroll_width, info.scroll_height), (0.0, 0.0));
}

#[test]
fn a_cell_with_no_overflow_has_no_scroll_excess() {
    let dom = laid_out(
        r#"<!DOCTYPE html><body style="margin:0"><style>td { padding: 0 }</style>
        <table style="border-spacing:0"><tr><td id="c" style="width:50px;height:20px"></td></tr></table></body>"#,
    );
    let info = scroll_info(&dom, "#c");
    assert_eq!((info.client_width, info.client_height), (50.0, 20.0));
    // A cell that fits its client box has no scrollable overflow, so
    // `scrollWidth`/`scrollHeight` must stay at zero rather than report the
    // client size.
    assert_eq!((info.scroll_width, info.scroll_height), (0.0, 0.0));
}

#[test]
fn a_row_and_a_cell_report_their_own_client_box() {
    let dom = laid_out(
        r#"<!DOCTYPE html><body style="margin:0"><style>td { padding: 0 }</style>
        <table style="border-spacing:0"><tr id="r"><td id="c" style="width:50px;height:20px"></td></tr></table></body>"#,
    );
    let row = scroll_info(&dom, "#r");
    assert_eq!((row.client_width, row.client_height), (50.0, 20.0));
    let cell = scroll_info(&dom, "#c");
    assert_eq!((cell.client_width, cell.client_height), (50.0, 20.0));
}
