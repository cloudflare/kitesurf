// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! IntersectionObserver geometry that does not depend on a vendor patch outside
//! `geometry.rs`: boxless targets, a shadow target reaching its host's ancestors, and
//! `scrollMargin` not growing a non-scrollable or `overflow: clip` ancestor.

#![cfg(test)]

use crate::DomHandle;

fn geometry(dom: &DomHandle, target: u32, root: i32) -> serde_json::Value {
    let json = dom
        .intersection_geometry(target, root, Vec::new(), Vec::new(), 0.0, 0.0, true)
        .unwrap_or_else(|_| panic!("intersection geometry failed"));
    serde_json::from_str(&json).expect("geometry JSON")
}

const IO_BOXLESS_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
html, body { margin: 0 }
#contents { display: contents }
#none { display: none; width: 50px; height: 50px }
</style></head><body>
<div id="contents"><span style="display:block;width:10px;height:10px"></span></div>
<div id="none"></div>
</body></html>"#;

#[test]
fn a_boxless_target_has_no_intersection_geometry() {
    let dom = DomHandle::new(IO_BOXLESS_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    for selector in ["#contents", "#none"] {
        let target = dom.query_selector(selector).expect(selector) as u32;
        let g = geometry(&dom, target, -1);
        assert_eq!(g["isIntersecting"], false, "{selector} is not intersecting");
        assert_eq!(g["target"]["width"], 0.0, "{selector} target width");
        assert_eq!(g["target"]["height"], 0.0, "{selector} target height");
        assert_eq!(
            g["intersectionRect"]["width"], 0.0,
            "{selector} intersection width"
        );
        assert_eq!(
            g["rootBounds"]["width"], 0.0,
            "{selector} root bounds are zero"
        );
    }
}

const IO_PRECISION_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
body { margin: 0 }
#t { display: inline-block; width: 100px; height: 100px }
</style></head><body>
<div style="white-space:nowrap"><span style="display:inline-block;width:972.15625px;height:10px"></span><div id="t"></div></div>
</body></html>"#;

#[test]
fn intersection_geometry_json_preserves_f32_precision() {
    let dom = DomHandle::new(IO_PRECISION_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let target = dom.query_selector("#t").expect("#t") as u32;
    let g = geometry(&dom, target, -1);
    assert_eq!(
        g["target"]["right"].as_f64(),
        Some(1072.15625_f32 as f64),
        "{g}"
    );
}

const IO_SHADOW_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
html, body { margin: 0 }
#host { width: 200px; height: 200px }
</style></head><body>
<div id="host"></div>
</body></html>"#;

#[test]
fn a_shadow_target_reaches_an_ancestor_root_through_its_host() {
    let dom = DomHandle::new(IO_SHADOW_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    let host = dom.query_selector("#host").expect("#host") as u32;
    let root = dom.attach_shadow(host, "open") as u32;
    assert!(root > 0, "shadow root attaches");

    let target = dom.create_element("div");
    dom.set_attribute(target, "style", "width:50px;height:50px");
    assert!(dom.append_child_node(root, target));
    dom.resolve_layout();

    let g = geometry(&dom, target, host as i32);
    assert_eq!(
        g["isIntersecting"], true,
        "a shadow target is in its host's containing-block chain"
    );
    assert_eq!(g["target"]["width"], 50.0);
}

const IO_SLOT_CYCLE_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
html, body { margin: 0 }
#host { width: 200px; height: 200px }
</style></head><body>
<div id="host"></div>
</body></html>"#;

#[test]
fn a_slot_moved_under_its_slotted_node_does_not_cycle_the_containing_block_walk() {
    let dom = DomHandle::new(IO_SLOT_CYCLE_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    let host = dom.query_selector("#host").expect("#host") as u32;
    let root = dom.attach_shadow(host, "open") as u32;
    let slot = dom.create_element("slot");
    assert!(dom.append_child_node(root, slot));
    let target = dom.create_element("div");
    assert!(dom.set_attribute(target, "style", "width:50px;height:50px"));
    assert!(dom.append_child_node(host, target));
    dom.resolve_layout();

    // Moving the slot under its slotted node clears the assignment; resolving
    // with that shape must still leave a finite containing-block walk.
    assert!(dom.append_child_node(target, slot));
    dom.resolve_layout();

    let g = geometry(&dom, target, -1);
    assert_eq!(g["target"]["width"], 50.0, "{g}");
    assert_eq!(g["isIntersecting"], true, "{g}");
}

const IO_SCROLL_MARGIN_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
html, body { margin: 0 }
#root { position: relative; width: 200px; height: 200px }
#wrap { width: 100px; height: 100px; overflow: visible }
#target { width: 50px; height: 50px; margin-left: -20px }
</style></head><body>
<div id="root"><div id="wrap"><div id="target"></div></div></div>
</body></html>"#;

#[test]
fn scroll_margin_does_not_grow_a_non_scrollable_ancestor() {
    let dom = DomHandle::new(IO_SCROLL_MARGIN_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let root = dom.query_selector("#root").expect("#root") as u32;
    let target = dom.query_selector("#target").expect("#target") as u32;
    let json = dom
        .intersection_geometry(
            target,
            root as i32,
            Vec::new(),
            vec![10.0, 0.0, 10.0, 0.0, 10.0, 0.0, 10.0, 0.0],
            0.0,
            0.0,
            true,
        )
        .unwrap_or_else(|_| panic!("intersection geometry failed"));
    let g: serde_json::Value = serde_json::from_str(&json).expect("geometry JSON");

    // The target is 50px wide and 20px of it hang outside the 100px wrap, so
    // the intersection is 30px: scrollMargin must not add 10px to a
    // non-scrollable ancestor (the 200px root does not clip it).
    assert!(
        (g["intersectionRect"]["width"].as_f64().unwrap() - 30.0).abs() < 0.01,
        "scrollMargin grew a non-scrollable ancestor: {}",
        g["intersectionRect"]["width"]
    );
    assert!(
        (g["intersectionRatio"].as_f64().unwrap() - 0.6).abs() < 0.01,
        "ratio must be 30/50, not an expanded 40/50: {}",
        g["intersectionRatio"]
    );
}

const IO_OVERFLOW_CLIP_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
html, body { margin: 0 }
#root { position: relative; width: 200px; height: 200px }
#wrap { width: 100px; height: 100px; overflow: clip }
#target { width: 50px; height: 50px; margin-left: -20px }
</style></head><body>
<div id="root"><div id="wrap"><div id="target"></div></div></div>
</body></html>"#;

#[test]
fn scroll_margin_does_not_grow_an_overflow_clip_ancestor() {
    let dom = DomHandle::new(IO_OVERFLOW_CLIP_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let root = dom.query_selector("#root").expect("#root") as u32;
    let target = dom.query_selector("#target").expect("#target") as u32;
    let json = dom
        .intersection_geometry(
            target,
            root as i32,
            Vec::new(),
            vec![10.0, 0.0, 10.0, 0.0, 10.0, 0.0, 10.0, 0.0],
            0.0,
            0.0,
            true,
        )
        .unwrap_or_else(|_| panic!("intersection geometry failed"));
    let g: serde_json::Value = serde_json::from_str(&json).expect("geometry JSON");

    assert!(
        (g["intersectionRect"]["width"].as_f64().unwrap() - 30.0).abs() < 0.01,
        "overflow: clip is not a scroll container: {}",
        g["intersectionRect"]["width"]
    );
}
