// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;

const BEFORE: i32 = 1;
const AFTER: i32 = 2;

const HTML: &str = r##"<!DOCTYPE html>
<html><head><style>
* { margin: 0; padding: 0; }
.box { position: relative; width: 100px; height: 100px; }
#flow::after { content: "AFTER"; display: block; width: 100px; height: 100px; }
#flow.hide::after { content: none; }
#abs::before { content: ""; position: absolute; left: 50px; top: 0; width: 50px; height: 100px; }
#clip::after { content: ""; position: absolute; inset: 0; }
#clip { clip-path: inset(0 50px 0 0); }
</style></head><body>
<div id="flow" class="box"></div>
<div id="abs" class="box"></div>
<div id="clip" class="box"></div>
</body></html>"##;

fn dom() -> DomHandle {
    let dom = DomHandle::new(HTML, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn node(dom: &DomHandle, selector: &str) -> i32 {
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id > 0, "{selector} must exist");
    id
}

#[test]
fn reports_the_pseudo_element_of_the_hit_element() {
    let dom = dom();
    let (flow, abs) = (node(&dom, "#flow"), node(&dom, "#abs"));

    assert_eq!(dom.element_at_document_point_js(50.0, 50.0), flow);
    assert_eq!(dom.pseudo_kind_at_point(50.0, 50.0), AFTER);

    assert_eq!(dom.element_at_document_point_js(75.0, 150.0), abs);
    assert_eq!(dom.pseudo_kind_at_point(75.0, 150.0), BEFORE);
    assert_eq!(dom.element_at_document_point_js(25.0, 150.0), abs);
    assert_eq!(dom.pseudo_kind_at_point(25.0, 150.0), 0);
}

#[test]
fn reports_nothing_once_the_pseudo_element_is_gone() {
    let dom = dom();
    let flow = node(&dom, "#flow");
    assert!(dom.set_attribute(flow as u32, "class", "box hide"));

    assert_eq!(dom.element_at_document_point_js(50.0, 50.0), flow);
    assert_eq!(dom.pseudo_kind_at_point(50.0, 50.0), 0);
}

#[test]
fn skips_a_pseudo_element_that_its_clipped_element_hides() {
    let dom = dom();
    let clip = node(&dom, "#clip");

    assert_eq!(dom.element_at_document_point_js(25.0, 250.0), clip);
    assert_eq!(dom.pseudo_kind_at_point(25.0, 250.0), AFTER);
    assert_ne!(dom.element_at_document_point_js(75.0, 250.0), clip);
    assert_eq!(dom.pseudo_kind_at_point(75.0, 250.0), 0);
}
