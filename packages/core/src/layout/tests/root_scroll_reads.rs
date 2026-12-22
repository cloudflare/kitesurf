// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The scrollable size of the root covers boxes at any depth, wherever the page is scrolled,
//! and follows incremental edits.

use crate::test_support::query_selector_id;
use crate::DomHandle;

const DEPTH: usize = 40;

fn page(leaf_style: &str) -> String {
    let (open, close) = ("<div>".repeat(DEPTH), "</div>".repeat(DEPTH));
    format!(
        "<!DOCTYPE html><style>body {{ margin: 0 }} div {{ padding: 10px 0 0 5px }}\
         p {{ margin: 0 }}</style><body>{open}<p id=leaf style='{leaf_style}'></p>\
         <p style='height:30px;transform:translateX(20px)'></p>{close}"
    )
}

fn open(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn root_excess(dom: &DomHandle) -> (f64, f64) {
    let root = query_selector_id(dom, "html");
    let info = dom.read_scroll_info(root).expect("root scroll info");
    (info.scroll_width, info.scroll_height)
}

#[test]
fn root_scroll_size_after_an_edit_matches_a_fresh_page() {
    let dom = open(&page("width:900px;height:500px"));
    // The leaf starts 200px in and 400px down, so it reaches 200 + 900 - 800 past the viewport.
    // The 30px paragraph below it reaches 400 + 500 + 30 - 600.
    assert_eq!(root_excess(&dom), (300.0, 330.0));
    let leaf = query_selector_id(&dom, "#leaf");
    let edited = "width:700px;height:900px;margin-bottom:11px";
    assert!(dom.set_attribute(leaf, "style", edited));
    dom.resolve_layout();
    let fresh = root_excess(&open(&page(edited)));
    assert_eq!(root_excess(&dom), fresh);
    assert_eq!(fresh, (100.0, 741.0));
    dom.set_page_scroll(0.0, 250.0);
    assert_eq!(root_excess(&dom), fresh, "scrolling changes no size");
}
