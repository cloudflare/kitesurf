// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Listbox rows are one option line tall, and an `<optgroup>` adds its label row above.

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
fn listbox_rows_and_optgroup_indent() {
    let html = concat!(
        "<!DOCTYPE html><style>",
        "html,body{margin:0}",
        "select{font:16px/20px Ahem;margin:0;padding:0;border:1px solid;box-sizing:border-box}",
        "</style>",
        "<select id=s1 multiple><option>1</option></select>",
        "<select id=s3 multiple><option>1</option><optgroup id=g label=\"2\"><option>3</option></optgroup></select>",
    );
    let dom = laid_out(html);
    let s1 = rect(&dom, "#s1");
    assert!(
        (s1[2] - 22.0).abs() < 0.3 && (s1[3] - 82.75).abs() < 0.3,
        "s1 {s1:?}, want 22 x 82.75"
    );
    let s3 = rect(&dom, "#s3");
    assert!((s3[2] - 40.0).abs() < 0.3, "s3 width {}, want 40", s3[2]);
    let group = rect(&dom, "#g");
    assert!(
        (group[2] - 38.0).abs() < 0.3 && (group[3] - 40.4).abs() < 0.3,
        "optgroup {group:?}, want 38 x 40.4"
    );
}
