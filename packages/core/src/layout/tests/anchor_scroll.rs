// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use super::inline_eviction::{is_evicted, setup_with};
use crate::test_support::query_selector_id;
use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn client_origin(dom: &DomHandle, node: u32) -> (f32, f32) {
    let node = dom.resolve_node_id(node).expect("node");
    let doc = dom.doc_for_test().borrow();
    let scroll = doc.layout.scroll();
    let rect = wave_layout::query::bounding_client_rect(doc.layout.fragments(), node, scroll);
    let rect = rect.expect("box");
    (rect.x, rect.y)
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

const PAGE: &str = r#"<!DOCTYPE html><style>
body { margin: 0 }
#rel { position: relative; width: 300px; height: 200px }
#sc { position: relative; width: 100px; height: 100px; overflow: auto }
#a { position: absolute; left: 10px; top: 10px; width: 20px; height: 20px }
#t { position: absolute; position-anchor: --a; top: anchor(bottom); left: anchor(left);
     width: 10px; height: 10px }
</style><div id=rel><div id=sc><div id=a style="anchor-name:--a"></div>
<div style="height:300px"></div></div><div id=t></div></div>"#;

#[test]
fn an_anchored_box_follows_its_anchor_scrolling() {
    let dom = laid_out(PAGE);
    let sc = query_selector_id(&dom, "#sc");
    let t = query_selector_id(&dom, "#t");
    let before = client_origin(&dom, t);
    assert!(close(before.0, 10.0) && close(before.1, 30.0), "{before:?}");
    assert!(dom.write_scroll_offset(sc, 0.0, 30.0).is_some());
    dom.resolve_layout();
    let after = client_origin(&dom, t);
    assert!(close(after.1, before.1 - 30.0), "{after:?}");
    assert!(close(after.0, before.0), "{after:?}");
    assert_eq!(
        dom.element_from_point(after.0 + 5.0, after.1 + 5.0),
        t as i32
    );
    assert_ne!(
        dom.element_from_point(before.0 + 5.0, before.1 + 5.0),
        t as i32
    );
    assert!(dom.write_scroll_offset(sc, 0.0, 0.0).is_some());
    dom.resolve_layout();
    let back = client_origin(&dom, t);
    assert!(
        close(back.0, before.0) && close(back.1, before.1),
        "{back:?}"
    );
}

#[test]
fn a_box_in_the_anchors_scroller_moves_once() {
    let html = r#"<!DOCTYPE html><style>
body { margin: 0 }
#sc { position: relative; width: 100px; height: 100px; overflow: auto }
#a { position: absolute; left: 10px; top: 10px; width: 20px; height: 20px }
#t { position: absolute; position-anchor: --a; top: anchor(bottom); left: anchor(left);
     width: 10px; height: 10px }
</style><div id=sc><div id=a style="anchor-name:--a"></div><div id=t></div>
<div style="height:300px"></div></div>"#;
    let dom = laid_out(html);
    let sc = query_selector_id(&dom, "#sc");
    let t = query_selector_id(&dom, "#t");
    let before = client_origin(&dom, t);
    assert!(close(before.1, 30.0), "{before:?}");
    assert!(dom.write_scroll_offset(sc, 0.0, 30.0).is_some());
    dom.resolve_layout();
    let after = client_origin(&dom, t);
    assert!(close(after.1, before.1 - 30.0), "{after:?}");
}

#[test]
fn a_positioned_box_without_an_anchor_does_not_move() {
    let html = PAGE.replace(
        "top: anchor(bottom); left: anchor(left);",
        "top: 10px; left: 10px;",
    );
    let dom = laid_out(&html);
    let sc = query_selector_id(&dom, "#sc");
    let t = query_selector_id(&dom, "#t");
    let before = client_origin(&dom, t);
    assert!(dom.write_scroll_offset(sc, 0.0, 30.0).is_some());
    dom.resolve_layout();
    let after = client_origin(&dom, t);
    assert!(close(after.0, before.0) && close(after.1, before.1));
}

#[test]
fn an_anchored_box_keeps_its_own_text_and_grid() {
    let payload_kind = |html: &str| {
        let dom = laid_out(html);
        let doc = dom.doc_for_test().borrow();
        let fragments = doc.layout.fragments();
        let node = dom
            .resolve_node_id(query_selector_id(&dom, "#t"))
            .expect("node");
        let id = fragments.fragments_for_node(node)[0];
        let payload = fragments.get(id).expect("fragment").payload();
        std::mem::discriminant(&payload)
    };
    for (style, content) in [("", "tip"), ("display: grid", "<b>a</b><b>b</b>")] {
        let anchored = PAGE.replace(
            "<div id=t></div>",
            &format!("<div id=t style='{style}'>{content}</div>"),
        );
        let plain = anchored.replace(
            "top: anchor(bottom); left: anchor(left);",
            "top: 30px; left: 10px;",
        );
        assert_eq!(payload_kind(&anchored), payload_kind(&plain), "{style}");
    }
}

#[test]
fn text_of_an_anchored_box_is_there_when_its_anchor_scrolls_into_view() {
    let html = PAGE
        .replace("left: 10px; top: 10px;", "left: 10px; top: 5000px;")
        .replace("height:300px", "height:6000px")
        .replace("<div id=t></div>", "<div id=t>tip</div>");
    let dom = setup_with(&html, Some(2.0));
    dom.doc_for_test()
        .borrow_mut()
        .layout
        .release_far_text_for_print();
    assert!(is_evicted(&dom, "t"), "precondition: the text is far away");
    let sc = query_selector_id(&dom, "#sc");
    assert!(dom.write_scroll_offset(sc, 0.0, 4950.0).is_some());
    let _ = dom.render_scene(0, 0, 0, 0, false, false);
    let (_, y) = client_origin(&dom, query_selector_id(&dom, "#t"));
    assert!(close(y, 70.0), "{y}");
    assert!(!is_evicted(&dom, "t"), "the text is on screen");
}
