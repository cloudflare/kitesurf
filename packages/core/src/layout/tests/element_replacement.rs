// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! An element whose `content` holds an image becomes a replaced box without children.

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

const STYLE: &str = concat!(
    "<!DOCTYPE html><style>html,body{margin:0}",
    "details{content:linear-gradient(blue,red)}summary{display:inline-table}</style>",
);

#[test]
fn content_image_replaces_element_with_zero_intrinsic_box() {
    let dom = laid_out(&format!(
        "{STYLE}<details id=d open><summary id=s>x</summary></details>"
    ));
    let details = rect(&dom, "#d");
    assert!(
        details[2].abs() < 0.1 && details[3].abs() < 0.1,
        "details {details:?}, want 0x0"
    );
    let body = rect(&dom, "body");
    assert!(body[3].abs() < 0.1, "body height {}, want 0", body[3]);
    let summary = rect(&dom, "#s");
    assert!(
        summary[2].abs() < 0.1 && summary[3].abs() < 0.1,
        "summary {summary:?}, want no box"
    );

    let sized = laid_out(&format!(
        "{STYLE}<details id=d open style=\"width:40px;height:20px\"><summary id=s>x</summary></details>"
    ));
    let details = rect(&sized, "#d");
    assert!(
        (details[2] - 40.0).abs() < 0.1 && (details[3] - 20.0).abs() < 0.1,
        "sized details {details:?}, want 40x20"
    );
}
