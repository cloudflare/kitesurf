// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Date, time, file and color inputs have their own natural sizes, not the text field's.

use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    super::form_control_baseline::deliver_ahem(&dom);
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
fn date_file_and_color_input_natural_sizes() {
    let html = concat!(
        "<!DOCTYPE html><style>",
        "html,body{margin:0}",
        "input{display:inline-block;margin:0;padding:0;border:0;font-family:Ahem}",
        "</style>",
        "<input id=file10 type=file style=\"font-size:10px\">",
        "<input id=file16 type=file style=\"font-size:16px\">",
        "<input id=file20 type=file style=\"font-size:20px\">",
        "<input id=color type=color>",
        "<input id=date16 type=date style=\"font-size:16px\">",
        "<input id=date20 type=date style=\"font-size:20px\">",
        "<input id=datepad type=date style=\"font-size:16px;padding:3px;border:2px solid\">",
    );
    let dom = laid_out(html);
    for (id, want) in [("#file10", 340.0), ("#file16", 544.0), ("#file20", 680.0)] {
        let width = rect(&dom, id)[2];
        assert!(
            (width - want).abs() < 0.1,
            "{id}: width {width}, want {want}"
        );
    }
    let color = rect(&dom, "#color");
    assert!(
        (color[2] - 50.0).abs() < 0.1 && (color[3] - 27.0).abs() < 0.1,
        "color input border box {color:?}"
    );
    for (id, size) in [("#date16", 16.0_f32), ("#date20", 20.0)] {
        let width = rect(&dom, id)[2];
        let want = (9.4 * size).ceil();
        assert!(
            (width - want).abs() < 0.1,
            "{id}: width {width}, want {want}"
        );
    }
    let padded = rect(&dom, "#datepad");
    let want_padded = (9.4 * 16.0_f32).ceil() + 6.0 + 4.0;
    assert!(
        (padded[2] - want_padded).abs() < 0.1,
        "padded date width {}, want {want_padded}",
        padded[2]
    );
}
