// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

//! CSSOM-View hit testing: the viewport bound, `pointer-events`, and
//! `clip-path: url()`.

use crate::DomHandle;

fn hit(dom: &DomHandle, x: f32, y: f32) -> i32 {
    // The CSSOM-View entry: the shim hands over document coordinates (client
    // plus page scroll) and the viewport bound is checked in client space.
    dom.element_from_point_in_viewport(x, y)
}

const VIEWPORT_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>html, body { margin: 0; height: 100% }</style></head>
<body><div id="box" style="width:100px;height:100px"></div></body></html>"#;

#[test]
fn points_outside_the_viewport_are_not_hit() {
    let dom = DomHandle::new(VIEWPORT_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    for (x, y) in [
        (-1.0f32, 10.0f32),
        (10.0, -1.0),
        (801.0, 10.0),
        (10.0, 601.0),
    ] {
        assert_eq!(hit(&dom, x, y), -1, "({x}, {y}) is outside the viewport");
    }
    // Negative control: a point inside the viewport still hits a box.
    assert!(
        hit(&dom, 50.0, 50.0) > 0,
        "a point inside the viewport must hit"
    );
}

const SCROLLED_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
html, body { margin: 0 }
#gap { height: 1500px }
#far { width: 100px; height: 100px }
</style></head>
<body><div id="gap"></div><div id="far"></div></body></html>"#;

#[test]
fn the_viewport_bound_is_checked_in_client_coordinates() {
    let dom = DomHandle::new(SCROLLED_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let far = dom.query_selector("#far").expect("#far");

    // Scrolled onto the box, the document point (50, 1550) is client (50, 550).
    dom.set_page_scroll(0.0, 1000.0);
    assert_eq!(hit(&dom, 50.0, 1550.0), far, "client (50, 550) hits #far");

    // Unscrolled, the same document point is below the fold, so CSSOM-View
    // bounds it out even though a box is there.
    dom.set_page_scroll(0.0, 0.0);
    assert_eq!(
        hit(&dom, 50.0, 1550.0),
        -1,
        "a document point below the viewport is not an elementFromPoint hit"
    );

    // Negative control: the document-coordinate hit test carries no viewport
    // bound and still reaches the box.
    assert_eq!(
        dom.element_from_point(50.0, 1550.0),
        far,
        "document-coordinate hit testing is independent of the page scroll"
    );
}

const POINTER_EVENTS_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
html, body { margin: 0 }
#wrap { position: absolute; inset: 0; pointer-events: none }
#hot { position: absolute; left: 10px; top: 10px; width: 50px; height: 50px;
       pointer-events: auto }
</style></head><body>
<div id="wrap"><div id="hot"></div></div>
</body></html>"#;

#[test]
fn pointer_events_none_skips_the_box_but_not_an_auto_child() {
    let dom = DomHandle::new(POINTER_EVENTS_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let hot = dom.query_selector("#hot").expect("#hot");
    let wrap = dom.query_selector("#wrap").expect("#wrap");
    assert!(hot > 0 && wrap > 0);

    assert_eq!(
        hit(&dom, 30.0, 30.0),
        hot,
        "a pointer-events:auto child must take the hit"
    );
    let outside = hit(&dom, 200.0, 200.0);
    assert_ne!(
        outside, wrap,
        "the pointer-events:none overlay itself must not be hit"
    );
}

const CLIP_BBOX_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
body { margin: 0 }
.box { width: 100px; height: 100px; margin: 100px; clip-path: url(#clip) }
</style></head><body>
<div class="box" id="box"></div>
<svg height="0"><clipPath id="clip" clipPathUnits="objectBoundingBox"
  transform="scale(0.01, 0.01)"><polygon points="50,0 100,50 50,100 0,50"/></clipPath></svg>
</body></html>"#;

#[test]
fn an_object_bounding_box_url_clip_path_rejects_outside_points() {
    let dom = DomHandle::new(CLIP_BBOX_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let box_id = dom.query_selector("#box").expect("#box");
    let body = dom.query_selector("body").expect("body");

    assert_eq!(
        hit(&dom, 150.0, 150.0),
        box_id,
        "the centre of the diamond is on the clipped box"
    );
    assert_eq!(
        hit(&dom, 120.0, 120.0),
        body,
        "a corner outside the diamond passes through to the body"
    );
}

const CLIP_USERSPACE_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
body { margin: 0 }
.box { width: 100px; height: 100px; margin: 100px; clip-path: url(#clip) }
</style></head><body>
<div class="box" id="box"></div>
<svg height="0"><clipPath id="clip" clipPathUnits="userSpaceOnUse">
  <polygon points="50,0 100,50 50,100 0,50"/></clipPath></svg>
</body></html>"#;

#[test]
fn a_user_space_url_clip_path_rejects_outside_points() {
    let dom = DomHandle::new(CLIP_USERSPACE_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let box_id = dom.query_selector("#box").expect("#box");
    let body = dom.query_selector("body").expect("body");

    assert_eq!(hit(&dom, 150.0, 125.0), box_id, "inside the diamond");
    assert_eq!(hit(&dom, 180.0, 120.0), body, "outside the diamond");
}

const CLIP_SCALED_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
body { margin: 0 }
#scaled { position: absolute; left: 0; top: 0; width: 100px; height: 100px;
          transform: scale(2); transform-origin: 0 0; clip-path: url(#clip) }
#inner { width: 100px; height: 100px }
</style></head><body>
<div id="scaled"><div id="inner"></div></div>
<svg height="0"><clipPath id="clip" clipPathUnits="objectBoundingBox"
  transform="scale(0.01, 0.01)"><polygon points="50,0 100,50 50,100 0,50"/></clipPath></svg>
</body></html>"#;

#[test]
fn a_url_clip_on_a_scaled_ancestor_is_evaluated_in_local_space() {
    let dom = DomHandle::new(CLIP_SCALED_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let inner = dom.query_selector("#inner").expect("#inner");
    let body = dom.query_selector("body").expect("body");

    // The 100px box is scaled 2x, so document (180, 100) is local (90, 50),
    // inside the diamond. Measuring it from the transformed bounding box would
    // read (180, 100) and reject it.
    assert_eq!(
        hit(&dom, 180.0, 100.0),
        inner,
        "a scaled ancestor's url clip must be tested in its local space"
    );
    // Negative control: the same scaled box, but outside the diamond.
    assert_eq!(
        hit(&dom, 20.0, 20.0),
        body,
        "a point outside the scaled diamond passes through to the body"
    );
}

const TEXT_LINK_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>body { margin: 0; font: 16px monospace }</style></head>
<body><p id="p">Page <a id="a">2</a> of 9</p></body></html>"#;

#[test]
fn a_text_hit_on_a_one_character_link_targets_the_link() {
    let dom = DomHandle::new(TEXT_LINK_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let link = dom.query_selector("#a").expect("#a") as u32;
    let paragraph = dom.query_selector("#p").expect("#p");
    let (left, top, width, height) = dom.test_get_inline_aware_rect(link);

    // Both edges of "2" are a text-node boundary: the left half resolves the
    // previous node's end and the right half the next node's start. The hit's
    // own text node must win at every point inside the link's box.
    for fraction in [0.1f32, 0.25, 0.5, 0.75, 0.9] {
        assert_eq!(
            hit(&dom, left + width * fraction, top + height / 2.0),
            link as i32,
            "the link must be hit at {fraction} of its width"
        );
    }
    // Negative control: the text before the link still resolves to <p>.
    assert_eq!(
        hit(&dom, left - width / 2.0, top + height / 2.0),
        paragraph,
        "text before the link must hit the paragraph"
    );
}

const CLIP_HUGE_RADIUS_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
body { margin: 0 }
.box { width: 100px; height: 100px; margin: 100px; clip-path: url(#clip) }
</style></head><body>
<div class="box" id="box"></div>
<svg height="0"><clipPath id="clip" clipPathUnits="objectBoundingBox">
  <circle cx="0.5" cy="0.5" r="1e40"/></clipPath></svg>
</body></html>"#;

#[test]
fn a_huge_circle_radius_is_tested_without_building_a_path() {
    let dom = DomHandle::new(CLIP_HUGE_RADIUS_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let box_id = dom.query_selector("#box").expect("#box");

    let start = std::time::Instant::now();
    let result = hit(&dom, 150.0, 150.0);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "a huge radius must not flatten into a path"
    );
    assert_eq!(result, box_id, "the circle covers the whole box");
}

const CLIP_NESTED_PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
body { margin: 0 }
.box { width: 200px; height: 200px; margin: 100px; clip-path: url(#clip) }
</style></head><body>
<div class="box" id="box"></div>
<svg height="0">
  <clipPath id="nested" clipPathUnits="objectBoundingBox">
    <circle cx="0.25" cy="0.25" r="0.25"/>
  </clipPath>
  <clipPath id="clip" clipPathUnits="objectBoundingBox" clip-path="url(#nested)">
    <rect width="0.5" height="0.5"/>
  </clipPath>
</svg>
</body></html>"#;

#[test]
fn a_nested_url_clip_path_intersects_the_reference() {
    let dom = DomHandle::new(CLIP_NESTED_PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let box_id = dom.query_selector("#box").expect("#box");
    let body = dom.query_selector("body").expect("body");

    assert_eq!(hit(&dom, 150.0, 150.0), box_id, "inside both shapes");
    assert_eq!(
        hit(&dom, 110.0, 110.0),
        body,
        "inside the rect but outside the nested circle"
    );
}
