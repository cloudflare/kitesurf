#![cfg(test)]
// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid container regressions for W6: resolved track rounding, container baselines,
//! second-pass flexible sizing, and aspect-ratio-derived block sizes.

use crate::DomHandle;

fn document(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.resolve_layout();
    dom
}

fn node(dom: &DomHandle, selector: &str) -> u32 {
    dom.query_selector(selector)
        .unwrap_or_else(|_| panic!("selector must match: {selector}")) as u32
}

fn grid_template(dom: &DomHandle, selector: &str, property: &str) -> String {
    let id = node(dom, selector);
    dom.computed_style_value(id, property)
        .unwrap_or_else(|| panic!("{property} has no computed value for {selector}"))
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_get_inline_aware_rect(node(dom, selector))
}

#[test]
fn percent_track_serializes_at_one_sixtieth_pixel() {
    // 0.3 * 800.0 is 240.00002 in f32; the resolved track list must snap to the
    // nearest 1/60th of a CSS pixel so it reports the exact used length.
    let dom = document(
        r#"<!DOCTYPE html><style>
          #grid { display: grid; width: 800px; grid-template-columns: 30% 15px; }
        </style><div id="grid"></div>"#,
    );

    assert_eq!(
        grid_template(&dom, "#grid", "grid-template-columns"),
        "240px 15px"
    );
}

#[test]
fn baseline_aligned_item_margin_is_counted_once() {
    let dom = document(
        r#"<!DOCTYPE html><style>
          body { margin: 0; font: 16px/20px monospace; }
          .row { display: flex; align-items: baseline; }
          .grid { display: inline-grid; grid-auto-flow: column; grid-template-rows: 100px; }
          .item { align-self: baseline; height: 40px; }
        </style>
        <div class="row">
          <div id="plain" class="grid"><div class="item">A</div><div class="item">B</div></div>
          <div id="margined" class="grid"><div class="item" style="margin-top: 20px">A</div><div class="item">B</div></div>
        </div>"#,
    );

    let plain_top = rect(&dom, "#plain").1;
    let margined_top = rect(&dom, "#margined").1;

    // The 20px top margin pushes the item's shared baseline down by 20px, so the two
    // baseline-aligned grids differ by exactly 20px. Counting the margin twice would
    // report the margined grid 40px higher.
    assert!(
        (plain_top - margined_top - 20.0).abs() < 0.5,
        "grid baseline double-counted the item's top margin: plain={plain_top}, margined={margined_top}",
    );
}

#[test]
fn min_height_stretches_flexible_rows() {
    let dom = document(
        r#"<!DOCTYPE html><style>
          #grid { display: grid; width: 100px; min-height: 200px; grid-template-rows: 1fr; }
          #item { height: 10px; }
        </style><div id="grid"><div id="item"></div></div>"#,
    );

    assert_eq!(grid_template(&dom, "#grid", "grid-template-rows"), "200px");
    let (_, _, _, height) = rect(&dom, "#grid");
    assert!(
        (height - 200.0).abs() < 0.5,
        "the 1fr row should fill the 200px min-height, container height={height}",
    );
}

#[test]
fn aspect_ratio_with_max_width_drives_auto_fill() {
    // max-width clamps the 100px inline size to 50px before the 2:1 aspect ratio derives
    // the block size, so a single 50px auto-fill track fits and the container is 50x25.
    let dom = document(
        r#"<!DOCTYPE html><style>
          #clamped { display: inline-grid; width: 100px; aspect-ratio: 2; max-width: 50px;
                     grid-template-columns: repeat(auto-fill, 50px); }
        </style><div id="clamped"></div>"#,
    );

    assert_eq!(
        grid_template(&dom, "#clamped", "grid-template-columns"),
        "50px"
    );
    let (_, _, width, height) = rect(&dom, "#clamped");
    assert!(
        (width - 50.0).abs() < 0.5,
        "container width should be 50px, got {width}"
    );
    assert!(
        (height - 25.0).abs() < 0.5,
        "container height should be 25px, got {height}"
    );
}

#[test]
fn aspect_ratio_height_stretches_flexible_rows() {
    // Both axes start `auto`; the 50px column and 1:1 ratio fix the block size, and the
    // second sizing pass must stretch the `1fr` row against that derived height.
    let dom = document(
        r#"<!DOCTYPE html><style>
          #grid { display: inline-grid; aspect-ratio: 1; grid-template-columns: 50px;
                  grid-template-rows: 1fr; }
        </style><div id="grid"></div>"#,
    );

    assert_eq!(grid_template(&dom, "#grid", "grid-template-rows"), "50px");
    let (_, _, width, height) = rect(&dom, "#grid");
    assert!(
        (width - 50.0).abs() < 0.5,
        "container width should be 50px, got {width}"
    );
    assert!(
        (height - 50.0).abs() < 0.5,
        "container height should be 50px, got {height}"
    );
}

#[test]
fn min_height_through_aspect_ratio_drives_auto_fill() {
    // min-height 60px transfers through the 1:1 aspect ratio to a 60px inline size, which
    // needs two 50px auto-fill tracks; the ratio then makes the container 100x100.
    let dom = document(
        r#"<!DOCTYPE html><style>
          #grid { display: inline-grid; aspect-ratio: 1 / 1; min-height: 60px;
                  grid-template-columns: repeat(auto-fill, 50px); }
        </style><div id="grid"></div>"#,
    );

    assert_eq!(
        grid_template(&dom, "#grid", "grid-template-columns"),
        "50px 50px"
    );
    let (_, _, width, height) = rect(&dom, "#grid");
    assert!(
        (width - 100.0).abs() < 0.5,
        "container width should be 100px, got {width}"
    );
    assert!(
        (height - 100.0).abs() < 0.5,
        "container height should be 100px, got {height}"
    );
}
