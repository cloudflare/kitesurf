// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! An SVG used as a replaced element with no intrinsic aspect ratio sizes each axis on
//! its own: a root `width`/`height` sizes only that axis, and the other axis comes from
//! the grid stretch or the default object size
//! (https://drafts.csswg.org/css-images/#default-sizing, CSS Grid §6.6). These mirror
//! `css/css-grid/alignment/grid-item-no-aspect-ratio-stretch-2..6.html`, whose `<img>`
//! sources are SVG documents with no `viewBox`.

#![cfg(test)]

use blitz_dom::node::{ImageData, SpecialElementData};

use crate::test_support::query_selector_id;
use crate::DomHandle;

/// Used size of `#item`: a 350x250 grid area holding one `<img>` whose source is an SVG
/// with `svg_root` on its `<svg>` element and a 5x5 blue rect inside.
///
/// The 5x5 rect keeps the content bounding box narrower than the declared axis: usvg
/// sizes a root that declares only one axis from that box, so the fixture catches an
/// intrinsic size read from the content instead of from the attribute.
fn item_size(svg_root: &str, alignment: &str) -> (f32, f32) {
    let src = format!(
        "data:image/svg+xml,<svg xmlns=\"http://www.w3.org/2000/svg\" {svg_root}>\
         <rect width=\"5\" height=\"5\" fill=\"blue\"/></svg>"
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

#[test]
fn a_declared_width_leaves_the_block_axis_to_the_grid() {
    // `width="20"` gives a 20px intrinsic width and no intrinsic height or ratio, so a
    // stretched height must not scale the width through a derived ratio.
    let width = r#"width="20""#;
    assert_size(
        item_size(width, "align-self: stretch"),
        (20.0, 250.0),
        "align-self: stretch",
    );
    assert_size(
        item_size(width, "justify-self: stretch"),
        (350.0, 150.0),
        "justify-self: stretch",
    );
    assert_size(
        item_size(width, "justify-self: stretch; align-self: stretch"),
        (350.0, 250.0),
        "both axes stretched",
    );
    assert_size(item_size(width, ""), (20.0, 150.0), "no alignment");
}

#[test]
fn a_declared_height_leaves_the_inline_axis_to_the_grid() {
    let height = r#"height="20""#;
    assert_size(
        item_size(height, "justify-self: stretch"),
        (350.0, 20.0),
        "justify-self: stretch",
    );
    assert_size(
        item_size(height, "align-self: stretch"),
        (300.0, 250.0),
        "align-self: stretch",
    );
    assert_size(item_size(height, ""), (300.0, 20.0), "no alignment");
}

#[test]
fn no_intrinsic_size_uses_the_default_object_size() {
    assert_size(
        item_size("", "justify-self: stretch; align-self: stretch"),
        (350.0, 250.0),
        "both axes stretched",
    );
    assert_size(item_size("", ""), (300.0, 150.0), "no alignment");
}

#[test]
fn a_view_box_ratio_still_transfers_between_axes() {
    // Negative control: a 2:1 `viewBox` is a real intrinsic ratio, so a definite inline
    // size transfers to the block axis instead of falling back to the 150px default.
    let view_box = r#"viewBox="0 0 100 50""#;
    assert_size(
        item_size(view_box, "justify-self: stretch"),
        (350.0, 175.0),
        "justify-self: stretch",
    );
    assert_size(item_size(view_box, ""), (350.0, 175.0), "no alignment");
    assert_size(
        item_size(view_box, "justify-self: stretch; align-self: stretch"),
        (350.0, 250.0),
        "both axes stretched",
    );
}
