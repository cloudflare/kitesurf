// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! An SVG used as a replaced element whose root declares a zero axis sizes the
//! declared axis from the attribute, not the content usvg falls back to, and
//! still exposes the `viewBox` ratio for the other axis. Mirrors the
//! `grid-item-aspect-ratio-stretch-3..4` and `-no-aspect-ratio-stretch-4..5` tests.

#![cfg(test)]

use blitz_dom::node::{ImageData, SpecialElementData};

use crate::test_support::query_selector_id;
use crate::DomHandle;

/// Used size of `#item`: a 350x250 grid area holding one `<img>` whose source
/// is an SVG with `svg_root` on its `<svg>` element and `body` as its content.
fn item_size(svg_root: &str, body: &str, alignment: &str) -> (f32, f32) {
    let src = format!(
        "data:image/svg+xml,<svg xmlns=\"http://www.w3.org/2000/svg\" {svg_root}>{body}</svg>"
    );
    let html = format!(
        "<!DOCTYPE html><html><head><style>\
           body {{ margin: 0; }}\
           #grid {{ display: grid; grid-template: 100% / 100%; width: 350px; height: 250px; }}\
           #item {{ {alignment} }}\
         </style></head><body>\
           <div id=\"grid\"><img id=\"item\" src='{src}'></div>\
         </body></html>"
    );

    let dom = DomHandle::new(&html, "https://test.example/");
    // The first resolve drains the data: URL, the second lays the loaded image out.
    dom.resolve_layout();
    dom.resolve_layout();

    let id = query_selector_id(&dom, "#item");
    let doc = dom.doc_for_test().borrow();
    let node = doc
        .as_ref()
        .get_node(crate::blitz_node_id(id))
        .expect("the img has a node");
    let loaded = node.element_data().is_some_and(|element| {
        matches!(
            element.special_data(),
            SpecialElementData::Image(image) if matches!(&**image, ImageData::Svg(_))
        )
    });
    assert!(loaded, "the data: SVG source never loaded for {svg_root:?}");

    let layout = node.final_layout();
    (layout.size.width, layout.size.height)
}

#[track_caller]
fn assert_size(got: (f32, f32), want: (f32, f32), what: &str) {
    assert!(
        (got.0 - want.0).abs() < 0.5 && (got.1 - want.1).abs() < 0.5,
        "{what}: expected {want:?}, got {got:?}"
    );
}

/// A blue circle whose content box is narrower than the declared axis, so a
/// size read from the content instead of the attribute is visible.
const CIRCLE: &str = "<circle cx=\"50%\" cy=\"50%\" r=\"50%\" fill=\"blue\"/>";

#[test]
fn a_zero_width_keeps_the_declared_axis_and_the_view_box_ratio() {
    // `width="0"` with a 1:2 `viewBox`: the declared zero width is a real
    // dimension, and `0 / 20` is a degenerate ratio, so the `viewBox` ratio
    // must be the intrinsic one. Reading `0 / 20` shadowed it, which dropped
    // the transfer between axes below.
    let root = r#"width="0px" height="20px" viewBox="0 0 50 100""#;
    assert_size(item_size(root, "", ""), (0.0, 20.0), "plain");
    // Negative control for the ratio: a 350px inline size transfers to 700px.
    assert_size(
        item_size(root, "", "justify-self: stretch"),
        (350.0, 700.0),
        "justify-self: stretch",
    );
    assert_size(
        item_size(root, "", "align-self: stretch"),
        (125.0, 250.0),
        "align-self: stretch",
    );
}

#[test]
fn a_zero_height_derives_the_block_axis_from_the_view_box_ratio() {
    let root = r#"width="20px" height="0px" viewBox="0 0 50 100""#;
    assert_size(item_size(root, "", ""), (20.0, 40.0), "plain");
    assert_size(
        item_size(root, "", "justify-self: stretch"),
        (350.0, 700.0),
        "justify-self: stretch",
    );
}

#[test]
fn a_zero_axis_without_a_ratio_reports_the_declared_axis() {
    // No `viewBox` and no usable ratio: the declared axis is authoritative,
    // even though usvg derives the stripped one from the content bounding box.
    assert_size(
        item_size(r#"width="0px" height="20px""#, CIRCLE, ""),
        (0.0, 20.0),
        "width=0 height=20",
    );
    assert_size(
        item_size(r#"width="20px" height="0px""#, CIRCLE, ""),
        (20.0, 0.0),
        "width=20 height=0",
    );
}
