// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid scroll containers include end padding in scrollable overflow.

#![cfg(test)]

use crate::DomHandle;
use crate::test_support::query_selector_id;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn scroll_box(dom: &DomHandle, selector: &str) -> (f64, f64, f64, f64) {
    let info = dom
        .read_scroll_info(query_selector_id(dom, selector))
        .expect("scroll info");
    (
        info.client_width,
        info.client_width + info.scroll_width,
        info.client_height,
        info.client_height + info.scroll_height,
    )
}

fn grid_page(overflow: &str, padding: u32) -> String {
    format!(
        "<!DOCTYPE html><style>body{{margin:0}}.g{{display:grid;box-sizing:border-box;width:60px;height:300px;padding:{padding}px;grid-template-columns:50px 50px;grid-template-rows:100px 100px;justify-content:center;align-content:center;overflow:{overflow}}}.it{{width:50px;height:100px}}</style>\
         <div class=\"g\" id=\"g\"><div class=\"it\"></div><div class=\"it\"></div><div class=\"it\"></div><div class=\"it\"></div></div>"
    )
}

#[test]
fn grid_scroll_overflow_adds_end_padding_only_for_scroll_containers() {
    for (overflow, padding, expected_scroll_width) in [
        ("hidden", 30, 110.0),
        ("visible", 30, 80.0),
        ("hidden", 0, 80.0),
        ("clip", 30, 80.0),
    ] {
        let dom = laid_out(&grid_page(overflow, padding));
        let (client_width, scroll_width, _, _) = scroll_box(&dom, "#g");
        assert_eq!(client_width, 60.0, "overflow {overflow}, padding {padding}");
        assert_eq!(
            scroll_width, expected_scroll_width,
            "overflow {overflow}, padding {padding}"
        );
    }
}

#[test]
fn grid_scroll_overflow_adds_bottom_end_padding() {
    let html = "<!DOCTYPE html><style>body{margin:0}.g{display:grid;box-sizing:border-box;width:200px;height:200px;padding:30px;grid-template-columns:100px;grid-template-rows:100px 100px;align-content:center;overflow:hidden}.it{width:100px;height:100px}</style>\
                <div class=\"g\" id=\"g\"><div class=\"it\"></div><div class=\"it\"></div></div>";
    let dom = laid_out(html);
    let (client_height, scroll_height) = {
        let (_, _, client_height, scroll_height) = scroll_box(&dom, "#g");
        (client_height, scroll_height)
    };
    assert_eq!(client_height, 200.0);
    assert_eq!(scroll_height, 230.0);
}
