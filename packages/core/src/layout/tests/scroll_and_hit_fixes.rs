// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

//! Regression tests for scroll state and hit testing fixes.

use crate::test_support::query_selector_id;
use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn hits_selector_at(dom: &DomHandle, selector: &str, x: f32, y: f32) -> bool {
    dom.element_from_point(x, y) == query_selector_id(dom, selector) as i32
}

#[test]
fn a_fixed_box_escapes_ancestor_and_root_overflow_clipping() {
    let fixed_root = r#"<!DOCTYPE html><style>
        html, body { overflow: hidden; margin: 0; }
        #div { position: fixed; top: 0; right: 0; bottom: 0; left: 0; overflow: scroll; }
    </style><div id="div"><div id="inner" style="height: 200vh"></div></div>"#;
    let dom = laid_out(fixed_root);
    assert!(
        hits_selector_at(&dom, "#inner", 400.0, 300.0),
        "the child inside the fixed scroller takes the hit"
    );

    let absolute_root = r#"<!DOCTYPE html><style>
        html, body { overflow: hidden; margin: 0; }
        #div { position: absolute; top: 0; right: 0; bottom: 0; left: 0; overflow: scroll; }
    </style><div id="div"><div id="inner" style="height: 200vh"></div></div>"#;
    let dom = laid_out(absolute_root);
    assert!(
        hits_selector_at(&dom, "#inner", 400.0, 300.0),
        "an abspos box escapes overflow-hidden ancestors below its containing block"
    );

    let wrapper = r#"<!DOCTYPE html><style>
        html, body { overflow: hidden; margin: 0; }
        #wrapper { overflow: hidden; height: 50px; }
        #div { position: fixed; inset: 0; overflow: scroll; }
    </style><div id="wrapper"><div id="div"><div id="inner" style="height: 200vh"></div></div></div>"#;
    let dom = laid_out(wrapper);
    assert!(
        hits_selector_at(&dom, "#inner", 400.0, 300.0),
        "a fixed box escapes a non-containing overflow-hidden wrapper"
    );

    let transformed = r#"<!DOCTYPE html><style>
        html, body { overflow: hidden; margin: 0; }
        #wrapper { overflow: hidden; height: 50px; transform: translateZ(0); }
        #div { position: fixed; inset: 0; overflow: scroll; }
    </style><div id="wrapper"><div id="div"><div id="inner" style="height: 200vh"></div></div></div>"#;
    let dom = laid_out(transformed);
    assert_eq!(
        dom.element_from_point(400.0, 300.0),
        query_selector_id(&dom, "html") as i32,
        "a transformed ancestor is the fixed containing block and clips"
    );
    assert!(
        hits_selector_at(&dom, "#inner", 400.0, 20.0),
        "a point inside the transformed clip still hits the fixed content"
    );

    let body_height = r#"<!DOCTYPE html><style>
        html, body { margin: 0; }
        html { overflow: visible; }
        body { overflow: hidden; height: 100px; }
        #div { position: fixed; inset: 0; overflow: scroll; }
    </style><div id="div"><div id="inner" style="height: 200vh"></div></div>"#;
    let dom = laid_out(body_height);
    assert!(
        hits_selector_at(&dom, "#inner", 400.0, 300.0),
        "body overflow does not clip a fixed box"
    );

    let body_zero = r#"<!DOCTYPE html><style>
        html, body { margin: 0; }
        html { overflow: visible; }
        body { overflow: hidden; height: 0; }
        #div { position: fixed; inset: 0; overflow: scroll; }
    </style><div id="div"><div id="inner" style="height: 200vh"></div></div>"#;
    let dom = laid_out(body_zero);
    assert!(
        hits_selector_at(&dom, "#inner", 400.0, 300.0),
        "a zero-height body does not clip a fixed box"
    );
}

fn scroll_state_offset(dom: &DomHandle, node: u32) -> (f32, f32) {
    let doc = dom.doc_for_test().borrow();
    let id = dom.resolve_node_id(node).expect("node id");
    let tree = doc.layout.fragments();
    let fragment = tree
        .fragments_for_node(id)
        .first()
        .copied()
        .or_else(|| tree.inline_fragment_for_node(id))
        .expect("node fragment");
    let offset = doc.layout.scroll().get(fragment);
    (offset.x, offset.y)
}

fn page_scroll_offset(dom: &DomHandle) -> (f32, f32) {
    let doc = dom.doc_for_test().borrow();
    let root = doc.layout.fragments().root().expect("root fragment");
    let offset = doc.layout.scroll().get(root);
    (offset.x, offset.y)
}

fn make_scroller(dom: &DomHandle, container: u32, extra_child: bool) -> u32 {
    let scroller = dom.create_element("div");
    assert!(dom.set_attribute(
        scroller,
        "style",
        "overflow:scroll;height:100px;width:100px;scrollbar-width:none"
    ));
    let child = dom.create_element("div");
    assert!(dom.set_attribute(child, "style", "height:200px;width:200px"));
    assert!(dom.append_child_node(scroller, child));
    if extra_child {
        let extra = dom.create_element("div");
        assert!(dom.set_attribute(extra, "style", "height:10px"));
        assert!(dom.append_child_node(scroller, extra));
    }
    assert!(dom.append_child_node(container, scroller));
    scroller
}

#[test]
fn a_recreated_scroller_starts_at_offset_zero() {
    for extra_child in [false, true] {
        let dom =
            laid_out(r#"<!DOCTYPE html><style>body{margin:0}</style><div id="container"></div>"#);
        let container = query_selector_id(&dom, "#container");
        let old = make_scroller(&dom, container, false);
        dom.resolve_layout();
        assert!(dom.write_scroll_offset(old, 10.0, 10.0).is_some());
        assert_eq!(scroll_state_offset(&dom, old), (10.0, 10.0));
        dom.set_page_scroll(0.0, 120.0);

        dom.resolve_layout();
        assert_eq!(
            scroll_state_offset(&dom, old),
            (10.0, 10.0),
            "a surviving scroller keeps its offset"
        );

        assert!(dom.remove_node(old));
        let new = make_scroller(&dom, container, extra_child);
        dom.resolve_layout();
        assert_eq!(
            scroll_state_offset(&dom, new),
            (0.0, 0.0),
            "a recreated scroller starts at zero with extra_child={extra_child}"
        );
        assert_eq!(
            page_scroll_offset(&dom),
            (0.0, 120.0),
            "the root page scroll survives layout"
        );
    }
}

#[test]
fn root_element_border_box_counts_in_document_scroll_excess() {
    let cases = [
        (
            r#"<!DOCTYPE html><style>html{height:300vh;margin:0}body{margin:0}</style>"#,
            1200.0,
        ),
        (
            r#"<!DOCTYPE html><style>html{height:300vh}body{margin:0}</style>"#,
            1200.0,
        ),
        (
            r#"<!DOCTYPE html><style>html{height:300vh;margin:0}body{margin:0}</style><div style="height:2000px"></div>"#,
            1400.0,
        ),
        (
            r#"<!DOCTYPE html><style>html{height:100vh;margin:0}body{margin:0}</style><div style="height:300vh"></div>"#,
            1200.0,
        ),
    ];
    for (html, expected_height) in cases {
        let dom = laid_out(html);
        let root = query_selector_id(&dom, "html");
        let info = dom.read_scroll_info(root).expect("root scroll info");
        assert_eq!(info.client_height, 600.0);
        assert_eq!(
            info.scroll_height, expected_height,
            "root scroll excess for {html}"
        );
    }
}
