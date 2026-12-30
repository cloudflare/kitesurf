// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Replaced element defaults: an empty `<object>` and an image with no source.

use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> [f32; 4] {
    let id = dom.query_selector(selector).expect("valid selector");
    assert!(id > 0, "{selector} must match");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    let doc = dom.doc_for_test();
    let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
    [rect.x, rect.y, rect.width, rect.height]
}

#[test]
fn an_embed_without_content_has_no_box() {
    let dom = laid_out("<!DOCTYPE html><div>x<embed id=a>y</div>");
    let id = dom.query_selector("#a").expect("valid selector");
    assert!(dom.test_client_rects(id as u32).is_empty());
}

#[test]
fn object_uses_default_replaced_size() {
    let html = concat!(
        "<!DOCTYPE html><style>html,body{margin:0}</style>",
        "<object id=a></object>",
        "<object id=b data=\"data:,\"></object>",
        "<object id=c style=\"width:50px\"></object>",
        "<object id=d type=\"image/png\"></object>",
        "<object id=e>text</object>",
        "<object id=f data=\"nope.png\"></object>",
    );
    let dom = laid_out(html);
    for (id, want) in [
        ("#a", [300.0, 150.0]),
        ("#b", [300.0, 150.0]),
        ("#c", [50.0, 150.0]),
    ] {
        let got = rect(&dom, id);
        assert!(
            (got[2] - want[0]).abs() < 0.1 && (got[3] - want[1]).abs() < 0.1,
            "{id}: {got:?}, want {want:?}"
        );
    }
    let image = rect(&dom, "#d");
    assert!(
        image[2].abs() < 0.1 && image[3].abs() < 0.1,
        "#d: {image:?}, want 0x0"
    );
    let text = rect(&dom, "#e");
    assert!(
        text[2] < 300.0 && text[3] < 150.0,
        "#e keeps its fallback text box: {text:?}"
    );
    let empty = rect(&dom, "#f");
    assert!(
        empty[2].abs() < 0.1 && (empty[3] - text[3]).abs() < 0.1,
        "#f is an empty inline as high as its font: {empty:?}"
    );
}

#[test]
fn image_without_a_source_has_zero_natural_size() {
    let html = concat!(
        "<!DOCTYPE html><style>html,body{margin:0}</style>",
        "<img id=a>",
        "<img id=b src>",
        "<img id=c src=\"\">",
        "<img id=d width=\"40\">",
    );
    let dom = laid_out(html);
    for id in ["#a", "#b", "#c"] {
        let got = rect(&dom, id);
        assert!(
            got[2].abs() < 0.1 && got[3].abs() < 0.1,
            "{id}: {got:?}, want 0x0"
        );
    }
    let sized = rect(&dom, "#d");
    assert!(
        (sized[2] - 40.0).abs() < 0.1 && sized[3].abs() < 0.1,
        "#d: {sized:?}, want 40x0"
    );
}
