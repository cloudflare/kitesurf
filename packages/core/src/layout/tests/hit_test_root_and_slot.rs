// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `elementFromPoint` fallbacks: the empty viewport canvas targets the root
//! element, and fallback text in a `display: contents` <slot> targets the
//! slot rather than the shadow host.

#![cfg(test)]

use crate::DomHandle;

const EMPTY_HTML: &str = r##"<!DOCTYPE html>
<html><head><style>
* { margin: 0; padding: 0; }
html, body { height: 0; }
</style></head><body></body></html>"##;

const HOST_HTML: &str = r##"<!DOCTYPE html>
<html><head><style>
* { margin: 0; padding: 0; }
body { width: 800px; font: 16px/20px monospace; }
#host { display: block; width: 100px; height: 100px; }
</style></head><body><div id="host"></div></body></html>"##;

#[test]
fn empty_viewport_canvas_targets_the_root_element() {
    let dom = DomHandle::new(EMPTY_HTML, "https://test.example/");
    dom.resolve_layout();

    let html = dom.query_selector("html").expect("query parses");
    assert!(html > 0, "<html> must exist");

    assert_eq!(
        dom.element_from_point(400.0, 400.0),
        html,
        "a point over the empty canvas inside the viewport targets <html>"
    );
}

#[test]
fn points_outside_the_viewport_miss() {
    let dom = DomHandle::new(EMPTY_HTML, "https://test.example/");
    dom.resolve_layout();

    for (x, y) in [
        (-5.0f32, 10.0f32),
        (9999.0, 10.0),
        (10.0, -5.0),
        (10.0, 9999.0),
    ] {
        assert_eq!(
            dom.element_from_point(x, y),
            -1,
            "({x}, {y}) is outside the viewport and must miss"
        );
    }
}

#[test]
fn fallback_text_in_a_slot_targets_the_slot() {
    let dom = DomHandle::new(HOST_HTML, "https://test.example/");
    let host = dom.query_selector("#host").expect("query parses") as u32;
    assert!(host > 0, "#host must exist");

    let root = dom.attach_shadow(host, "open") as u32;
    assert!(root > 0, "shadow root must attach");

    let slot = dom.create_element("slot");
    let text = dom.create_text_node("fallback");
    assert!(dom.append_child_node(slot, text));
    assert!(dom.append_child_node(root, slot));
    dom.resolve_layout();

    assert_eq!(
        dom.element_from_point(5.0, 5.0),
        slot as i32,
        "fallback text must resolve to its DOM parent <slot>, not the shadow host"
    );
}

#[test]
fn slotted_light_dom_text_targets_its_element() {
    let dom = DomHandle::new(HOST_HTML, "https://test.example/");
    let host = dom.query_selector("#host").expect("query parses") as u32;
    assert!(host > 0, "#host must exist");

    let root = dom.attach_shadow(host, "open") as u32;
    let slot = dom.create_element("slot");
    assert!(dom.append_child_node(root, slot));

    let span = dom.create_element("span");
    assert!(dom.set_attribute(span, "id", "light"));
    let text = dom.create_text_node("light");
    assert!(dom.append_child_node(span, text));
    assert!(dom.append_child_node(host, span));
    dom.resolve_layout();

    assert_eq!(
        dom.element_from_point(5.0, 5.0),
        span as i32,
        "slotted light-DOM text must resolve to <span id=light>"
    );
}

#[test]
fn hits_through_pseudos_of_hosts_and_slotted_elements_name_the_pseudo() {
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #host { width: 100px; height: 100px; }
          #host::before { content: "x"; display: block; height: 20px; }
          #light { position: relative; height: 40px; }
          #light::after { content: ""; position: absolute; inset: 20px 0 0; }
          #light.hide::after { content: none; }
        </style></head><body><div id="host"><div id="light"></div></div></body></html>"##,
        "https://test.example/",
    );
    let host = dom.query_selector("#host").expect("query parses");
    let light = dom.query_selector("#light").expect("query parses");
    let root = dom.attach_shadow(host as u32, "open") as u32;
    assert!(dom.append_child_node(root, dom.create_element("slot")));
    let hit = |y: f32| {
        (
            dom.element_from_point(50.0, y),
            dom.pseudo_kind_at_point(50.0, y),
        )
    };

    assert_eq!(hit(10.0), (host, 1), "::before of the host");
    assert_eq!(hit(30.0), (light, 0), "the slotted element itself");
    assert_eq!(hit(50.0), (light, 2), "::after of the slotted element");
    assert_eq!(hit(80.0), (host, 0), "the host itself");
    assert!(dom.set_attribute(light as u32, "class", "hide"));
    assert_eq!(hit(50.0), (light, 0), "a removed ::after is not hit");
}
