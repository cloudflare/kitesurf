// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! IntersectionObserver geometry that does not depend on a vendor patch outside
//! `geometry.rs`: boxless targets, a shadow target reaching its host's ancestors, and
//! `scrollMargin` not growing a non-scrollable or `overflow: clip` ancestor.

#![cfg(test)]

use crate::test_support::{intersection, named_intersection, NUMBERS_PER_TARGET};
use crate::DomHandle;

const NO_MARGIN: [f32; 8] = [0.0; 8];

fn geometry(dom: &DomHandle, target: u32, root: i32) -> serde_json::Value {
    geometry_with(dom, target, root, NO_MARGIN)
}

fn geometry_with(
    dom: &DomHandle,
    target: u32,
    root: i32,
    scroll_margin: [f32; 8],
) -> serde_json::Value {
    intersection(dom, target, root, [NO_MARGIN, scroll_margin])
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
fn intersection_geometry_preserves_f32_precision() {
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
    let margin = [10.0, 0.0, 10.0, 0.0, 10.0, 0.0, 10.0, 0.0];
    let g = geometry_with(&dom, target, root as i32, margin);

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
    let margin = [10.0, 0.0, 10.0, 0.0, 10.0, 0.0, 10.0, 0.0];
    let g = geometry_with(&dom, target, root as i32, margin);

    assert!(
        (g["intersectionRect"]["width"].as_f64().unwrap() - 30.0).abs() < 0.01,
        "overflow: clip is not a scroll container: {}",
        g["intersectionRect"]["width"]
    );
}

const IO_LIST_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
html, body { margin: 0 }
#list { height: 100px; overflow: auto }
i { display: block; height: 80px }
.hot { color: red }
.cut { clip-path: inset(0 0 40px 0) }
.cut.more { clip-path: inset(0 0 60px 0) }
.tall { height: 90px }
</style></head><body>
<div id="list"><i id="a" class="cut">a</i><i id="b">b</i><i id="c">c</i></div>
</body></html>"#;

#[test]
fn all_targets_are_read_as_if_each_was_the_only_one() {
    let dom = DomHandle::new(IO_LIST_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = |selector: &str| dom.query_selector(selector).expect(selector) as u32;
    let (list, a, b, c) = (id("#list"), id("#a"), id("#b"), id("#c"));
    let margin = [0.0, 0.0, 0.0, 0.0, 10.0, 0.0, 0.0, 0.0];
    let numbers = dom
        .intersection_geometries(
            &[-1, 3, list as i32, 1],
            &[NO_MARGIN, NO_MARGIN, NO_MARGIN, margin].concat(),
            &[a, b, u32::MAX, c],
            0.0,
            0.0,
        )
        .expect("geometry");
    let all = numbers.chunks(NUMBERS_PER_TARGET);
    let all: Vec<_> = all.map(named_intersection).collect();
    let alone = [
        geometry(&dom, a, -1),
        geometry(&dom, b, -1),
        geometry(&dom, u32::MAX, -1),
        geometry_with(&dom, c, list as i32, margin),
    ];
    assert_eq!(all, alone);
    assert_eq!(all[0]["intersectionRatio"], 0.5, "{}", all[0]);
    assert_eq!(all[1]["intersectionRatio"], 0.25, "{}", all[1]);
}

#[test]
fn the_geometry_epoch_moves_with_everything_that_moves_a_target() {
    let dom = DomHandle::new(IO_LIST_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = |selector: &str| dom.query_selector(selector).expect(selector) as u32;
    let (list, a, b) = (id("#list"), id("#a"), id("#b"));
    let set = |node: u32, class: &str| {
        assert!(dom.set_attribute(node, "class", class));
        dom.resolve_layout();
    };
    let cases: [(&str, &dyn Fn(), bool); 7] = [
        ("nothing", &|| dom.resolve_layout(), false),
        ("a color", &|| set(b, "hot"), false),
        ("another clip", &|| set(a, "cut more"), true),
        ("a size", &|| set(b, "tall"), true),
        (
            "a list that scrolls",
            &|| assert!(dom.write_scroll_offset(list, 0.0, 30.0).is_some()),
            true,
        ),
        (
            "a page that scrolls",
            &|| dom.set_page_scroll(0.0, 5.0),
            true,
        ),
        (
            "a frame",
            &|| drop(dom.render_scene(0, 5, 0, 0, false, true)),
            false,
        ),
    ];
    for (name, change, moves) in cases {
        let before = dom.geometry_epoch();
        assert_eq!(dom.geometry_epoch(), before, "a read is no change");
        change();
        assert_eq!(dom.geometry_epoch() != before, moves, "{name}");
    }
}

#[test]
fn a_non_finite_margin_yields_finite_geometry() {
    let dom = DomHandle::new(IO_LIST_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let target = dom.query_selector("#a").expect("#a") as u32;
    for bad in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
        let margin = [bad, 0.0, 0.0, 0.0, bad, 0.0, 0.0, 0.0];
        let numbers = dom
            .intersection_geometries(&[-1, 1], &[margin, margin].concat(), &[target], 0.0, 0.0)
            .expect("geometry");
        assert!(
            numbers.iter().all(|value| value.is_finite()),
            "{bad}: {numbers:?}"
        );
    }
}
