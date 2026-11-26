// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Checkbox, radio and range inputs take their default size from the layout measure rather
//! than from a CSS width and height, so grid stretch alignment can size them to the grid
//! area. Mirrors `/css/css-grid/stretch-grid-item-checkbox-input.html`,
//! `/css/css-grid/stretch-grid-item-radio-input.html` and
//! `/css/css-grid/alignment/grid-self-alignment-stretch-input-range.html`.

#![cfg(test)]

use crate::DomHandle;

/// A grid item alone in a `width` by `height` cell.
fn in_cell(width: f32, height: f32, item: &str) -> String {
    format!(
        "<div style=\"display:grid;width:{width}px;height:{height}px;\
         grid-template-rows:{height}px;grid-template-columns:{width}px\">{item}</div>"
    )
}

fn laid_out(body: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style=\"margin:0\">{body}"),
        "https://example.com/",
    );
    dom.resolve_layout();
    dom
}

/// The border-box size of the element matching `selector`.
fn size(dom: &DomHandle, selector: &str) -> (f32, f32) {
    let id = dom.query_selector(selector).unwrap_or(-1);
    assert!(id > 0, "selector must match: {selector}");
    let (_, _, width, height) = dom.test_get_inline_aware_rect(id as u32);
    (width, height)
}

#[test]
fn a_checkbox_fills_its_stretched_grid_area() {
    let dom = laid_out(&in_cell(
        50.0,
        50.0,
        "<input id=control type=checkbox style=\"margin:0\">",
    ));
    assert_eq!(size(&dom, "#control"), (50.0, 50.0));
}

#[test]
fn a_radio_fills_its_stretched_grid_area() {
    let dom = laid_out(&in_cell(
        50.0,
        50.0,
        "<input id=control type=radio style=\"margin:0\">",
    ));
    assert_eq!(size(&dom, "#control"), (50.0, 50.0));
}

#[test]
fn a_range_fills_its_stretched_grid_area() {
    let dom = laid_out(&in_cell(
        300.0,
        80.0,
        "<input id=control type=range style=\"margin:0\">",
    ));
    assert_eq!(size(&dom, "#control"), (300.0, 80.0));
}

// `normal` is `stretch` for a grid item (css-align-3 §6.1.1); the WPT range test covers it.
#[test]
fn place_self_normal_still_stretches_a_range() {
    let dom = laid_out(&in_cell(
        300.0,
        80.0,
        "<input id=control type=range style=\"margin:0;place-self:normal\">",
    ));
    assert_eq!(size(&dom, "#control"), (300.0, 80.0));
}

// The WPT test also stretches the range into a zero-sized cell, where it must collapse
// rather than floor at its intrinsic size.
#[test]
fn a_range_stretched_into_a_zero_cell_collapses() {
    let dom = laid_out(&in_cell(
        0.0,
        0.0,
        "<input id=control type=range style=\"margin:0\">",
    ));
    assert_eq!(size(&dom, "#control"), (0.0, 0.0));
}

const START_ALIGNED: &str = concat!(
    "<style>.cell{display:grid;width:200px;height:100px;",
    "grid-template-rows:100px;grid-template-columns:200px;place-items:start}</style>",
    "<div class=\"cell\"><input id=checkbox type=checkbox style=\"margin:0\"></div>",
    "<div class=\"cell\"><input id=radio type=radio style=\"margin:0\"></div>",
    "<div class=\"cell\"><input id=range type=range style=\"margin:0\"></div>",
);

#[test]
fn start_aligned_controls_keep_their_intrinsic_size() {
    let dom = laid_out(START_ALIGNED);
    assert_eq!(size(&dom, "#checkbox"), (14.0, 14.0));
    assert_eq!(size(&dom, "#radio"), (14.0, 14.0));
    // 129px wide and 1.3em tall: 20.8px at the default 16px font, snapped to 21 by the
    // layout rounding step.
    assert_eq!(size(&dom, "#range"), (129.0, 21.0));
}

const NORMAL_FLOW: &str = concat!(
    "<div><input id=checkbox type=checkbox style=\"margin:0\"></div>",
    "<div><input id=radio type=radio style=\"margin:0\"></div>",
    "<div><input id=range type=range style=\"margin:0\"></div>",
);

#[test]
fn a_control_outside_a_grid_keeps_its_intrinsic_size() {
    let dom = laid_out(NORMAL_FLOW);
    assert_eq!(size(&dom, "#checkbox"), (14.0, 14.0));
    assert_eq!(size(&dom, "#radio"), (14.0, 14.0));
    let (width, height) = size(&dom, "#range");
    assert_eq!(width, 129.0);
    // 1.3em is 20.8px, and the baseline gives the box a fractional offset, so pixel
    // snapping can land on either neighbour.
    assert!((height - 20.8).abs() < 1.0, "range height {height}");
}

// A definite author size is not stretched and does not fall back to the intrinsic size.
#[test]
fn author_width_and_height_override_the_intrinsic_size() {
    let dom = laid_out(concat!(
        "<style>.cell{display:grid;width:50px;height:50px;",
        "grid-template-rows:50px;grid-template-columns:50px}</style>",
        "<div class=\"cell\">",
        "<input id=checkbox type=checkbox style=\"margin:0;width:30px;height:20px\"></div>",
        "<div class=\"cell\">",
        "<input id=radio type=radio style=\"margin:0;width:30px;height:20px\"></div>",
        "<div class=\"cell\">",
        "<input id=range type=range style=\"margin:0;width:30px;height:20px\"></div>",
    ));
    for selector in ["#checkbox", "#radio", "#range"] {
        assert_eq!(size(&dom, selector), (30.0, 20.0), "{selector}");
    }
}
