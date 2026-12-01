// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Canvas 2D negative controls that the WPT suites cannot express: null and
//! non-finite argument handling, oversized-arc rejection, JSON text metrics,
//! pattern clipping for strokes, drawImage arity, and CSS colour normalization.

#![cfg(test)]

use crate::paint::canvas2d::{measure_text, serialize_css_color, CanvasRegistry, ResolvedImage};

fn no_images(_: u32) -> Option<ResolvedImage> {
    None
}

fn apply(reg: &mut CanvasRegistry, id: u32, ops: &str) -> i32 {
    reg.apply_ops(id, ops, &mut no_images)
}

fn pixel(reg: &mut CanvasRegistry, id: u32, x: i32, y: i32) -> [u8; 4] {
    let data = reg.get_image_data(id, x as i64, y as i64, 1, 1);
    [data[0], data[1], data[2], data[3]]
}

fn measure(font: &str) -> serde_json::Value {
    serde_json::from_str(&measure_text("A", font)).expect("TextMetrics JSON")
}

// ---------------------------------------------------------------------------
// Non-finite arguments and null-tolerant deserialization
// ---------------------------------------------------------------------------

#[test]
fn a_null_argument_does_not_drop_the_rest_of_the_batch() {
    let mut reg = CanvasRegistry::default();
    // `JSON.stringify` writes NaN as `null`; the moveTo is ignored, but the
    // rect and fill that follow must still run.
    let applied = apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[8,8]},
            {"o":"fillStyle","g":{"k":"color","c":"#ff0000"}},
            {"o":"beginPath"},
            {"o":"moveTo","a":[null,0]},
            {"o":"rect","a":[0,0,8,8]},
            {"o":"fill","s":"nonzero"}
        ]"##,
    );
    assert_eq!(applied, 6, "the null argument must not drop later ops");
    assert_eq!(pixel(&mut reg, 1, 4, 4), [255, 0, 0, 255]);
}

#[test]
fn nonfinite_path_arguments_are_ignored() {
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[10,10]},
            {"o":"fillStyle","g":{"k":"color","c":"#00ff00"}},
            {"o":"beginPath"},
            {"o":"moveTo","a":[0,0]},
            {"o":"lineTo","a":[10,0]},
            {"o":"arc","a":[null,0,5,0,6.283185307179586,1]},
            {"o":"arcTo","a":[null,10,0,10,1]},
            {"o":"ellipse","a":[null,0,5,5,0,0,6.283185307179586,1]},
            {"o":"rect","a":[null,0,5,5]},
            {"o":"roundRect","a":[null,0,5,5,1,1,1,1,1,1,1,1]},
            {"o":"lineTo","a":[10,10]},
            {"o":"lineTo","a":[0,10]},
            {"o":"fill","s":"nonzero"}
        ]"##,
    );
    assert_eq!(pixel(&mut reg, 1, 1, 1), [0, 255, 0, 255]);
    assert_eq!(pixel(&mut reg, 1, 5, 5), [0, 255, 0, 255]);
}

#[test]
fn a_finite_negative_radius_is_ignored_without_moving_the_current_point() {
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[10,10]},
            {"o":"fillStyle","g":{"k":"color","c":"#0000ff"}},
            {"o":"beginPath"},
            {"o":"moveTo","a":[0,0]},
            {"o":"lineTo","a":[10,0]},
            {"o":"arc","a":[5,5,-1,0,3.141592653589793,1]},
            {"o":"lineTo","a":[10,10]},
            {"o":"closePath"},
            {"o":"fill"}
        ]"##,
    );
    // The negative-radius arc is skipped, so the triangle (0,0)-(10,0)-(10,10)
    // is still filled.
    assert_eq!(pixel(&mut reg, 1, 8, 4), [0, 0, 255, 255]);
}

#[test]
fn an_arc_with_an_oversized_radius_is_skipped() {
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[10,10]},
            {"o":"fillStyle","g":{"k":"color","c":"#00ffff"}},
            {"o":"beginPath"},
            {"o":"moveTo","a":[0,0]},
            {"o":"arc","a":[5,5,1e308,0,3.141592653589793,0]},
            {"o":"lineTo","a":[10,0]},
            {"o":"lineTo","a":[10,10]},
            {"o":"lineTo","a":[0,10]},
            {"o":"fill"}
        ]"##,
    );
    // Rejecting the arc before kurbo flattens it avoids the multi-gigabyte
    // allocation, and the rest of the path still fills.
    assert_eq!(pixel(&mut reg, 1, 5, 5), [0, 255, 255, 255]);
}

#[test]
fn round_rect_with_oversized_radii_is_bounded() {
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[10,10]},
            {"o":"fillStyle","g":{"k":"color","c":"#ff00ff"}},
            {"o":"beginPath"},
            {"o":"moveTo","a":[0,0]},
            {"o":"roundRect","a":[0,0,1e40,1e40,1e40,1e40,1e40,1e40,1e40,1e40,1e40,1e40]},
            {"o":"lineTo","a":[10,0]},
            {"o":"lineTo","a":[10,10]},
            {"o":"lineTo","a":[0,10]},
            {"o":"fill"}
        ]"##,
    );
    // Scaling by the side length still leaves the corners far above the arc
    // limit, so the op is skipped and the rest of the path still fills.
    assert_eq!(pixel(&mut reg, 1, 5, 5), [255, 0, 255, 255]);
}

// ---------------------------------------------------------------------------
// Text metrics and gradients
// ---------------------------------------------------------------------------

#[test]
fn hanging_and_ideographic_do_not_collapse_onto_top_and_bottom() {
    let m = measure("50px sans-serif");
    let ascent = m["emHeightAscent"].as_f64().unwrap();
    let hanging = m["hangingBaseline"].as_f64().unwrap();
    let ideographic = m["ideographicBaseline"].as_f64().unwrap();
    let descent = m["emHeightDescent"].as_f64().unwrap();
    assert!(
        (hanging - ascent).abs() > f64::EPSILON,
        "hanging must not equal the top baseline"
    );
    assert!(
        (ideographic - descent).abs() > f64::EPSILON,
        "ideographic must not equal the bottom baseline"
    );
}

#[test]
fn a_nonzero_gradient_still_paints() {
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[10,10]},
            {"o":"fillStyle","g":{"k":"linear","v":[0,0,10,0],"stops":[[0,"#ff0000"],[1,"#ff0000"]]}},
            {"o":"fillRect","a":[0,0,10,10]}
        ]"##,
    );
    assert_eq!(pixel(&mut reg, 1, 5, 5), [255, 0, 0, 255]);
}

// ---------------------------------------------------------------------------
// Patterns, drawImage arity, and self-draw
// ---------------------------------------------------------------------------

fn red_source(reg: &mut CanvasRegistry, id: u32, size: u32) {
    apply(
        reg,
        id,
        &format!(r##"[{{"o":"resize","a":[{size},{size}]}}]"##),
    );
    reg.put_image_data(
        id,
        0.0,
        0.0,
        size,
        size,
        [255, 0, 0, 255].repeat((size * size) as usize),
    );
}

#[test]
fn a_stroke_rect_with_a_no_repeat_pattern_paints_only_its_tile() {
    let mut reg = CanvasRegistry::default();
    red_source(&mut reg, 2, 2);
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[4,4]},
            {"o":"fillStyle","g":{"k":"color","c":"#00ff00"}},
            {"o":"fillRect","a":[0,0,4,4]},
            {"o":"strokeStyle","g":{"k":"pattern","id":2,"rep":"canvas:no-repeat"}},
            {"o":"lineWidth","a":[4]},
            {"o":"strokeRect","a":[0,0,4,4]}
        ]"##,
    );
    assert_eq!(
        pixel(&mut reg, 1, 1, 1),
        [255, 0, 0, 255],
        "the stroke pattern paints inside its tile"
    );
    assert_eq!(
        pixel(&mut reg, 1, 3, 3),
        [0, 255, 0, 255],
        "a no-repeat stroke pattern must not pad into the rest of the stroke"
    );
}

#[test]
fn drawing_a_canvas_onto_itself_uses_a_snapshot() {
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[4,4]},
            {"o":"fillStyle","g":{"k":"color","c":"#00ff00"}},
            {"o":"fillRect","a":[0,0,2,2]}
        ]"##,
    );
    apply(
        &mut reg,
        1,
        r##"[{"o":"drawImage","s":"canvas","id":1,"a":[0,0,2,2,2,2,2,2]}]"##,
    );
    // The 2x2 green snapshot is copied to (2,2); the original stays in place.
    assert_eq!(pixel(&mut reg, 1, 0, 0), [0, 255, 0, 255]);
    assert_eq!(pixel(&mut reg, 1, 2, 2), [0, 255, 0, 255]);
}

#[test]
fn draw_image_with_two_arguments_uses_the_natural_size() {
    let mut reg = CanvasRegistry::default();
    red_source(&mut reg, 2, 4);
    apply(&mut reg, 1, r##"[{"o":"resize","a":[8,8]}]"##);
    apply(
        &mut reg,
        1,
        r##"[{"o":"drawImage","s":"canvas","id":2,"a":[2,2]}]"##,
    );
    assert_eq!(pixel(&mut reg, 1, 5, 5), [255, 0, 0, 255]);
    assert_eq!(pixel(&mut reg, 1, 7, 7), [0, 0, 0, 0]);
}

#[test]
fn draw_image_with_four_arguments_scales_the_natural_source() {
    let mut reg = CanvasRegistry::default();
    red_source(&mut reg, 2, 4);
    apply(&mut reg, 1, r##"[{"o":"resize","a":[8,8]}]"##);
    apply(
        &mut reg,
        1,
        r##"[{"o":"drawImage","s":"canvas","id":2,"a":[2,2,2,2]}]"##,
    );
    assert_eq!(pixel(&mut reg, 1, 3, 3), [255, 0, 0, 255]);
    assert_eq!(
        pixel(&mut reg, 1, 5, 5),
        [0, 0, 0, 0],
        "the destination is the explicit 2x2 rect, not the natural size"
    );
}

#[test]
fn draw_image_treats_a_negative_eight_argument_rectangle_as_coordinates() {
    let mut reg = CanvasRegistry::default();
    red_source(&mut reg, 2, 4);
    apply(&mut reg, 1, r##"[{"o":"resize","a":[8,8]}]"##);
    // A 9-argument call with sw=sh=dw=dh=-1 is a real (empty) rectangle, not
    // the omitted-source sentinel the 3- and 5-argument forms used to share.
    apply(
        &mut reg,
        1,
        r##"[{"o":"drawImage","s":"canvas","id":2,"a":[0,0,-1,-1,2,2,-1,-1]}]"##,
    );
    assert_eq!(pixel(&mut reg, 1, 2, 2), [0, 0, 0, 0]);
}

// ---------------------------------------------------------------------------
// CSS colour parsing
// ---------------------------------------------------------------------------

#[test]
fn css_grey_and_unclosed_rgb_are_accepted() {
    assert_eq!(serialize_css_color("grey").as_deref(), Some("#808080"));
    assert_eq!(
        serialize_css_color("rgb(0, 255, 0").as_deref(),
        Some("#00ff00")
    );
    // Negative controls: the canonical spellings stay accepted.
    assert_eq!(serialize_css_color("gray").as_deref(), Some("#808080"));
    assert_eq!(
        serialize_css_color("rgb(100%, 0%, 0%)").as_deref(),
        Some("#ff0000")
    );
}

#[test]
fn css_mixed_percentage_rgb_is_rejected() {
    assert_eq!(serialize_css_color("rgb(100%, 0, 0)"), None);
    assert_eq!(serialize_css_color("rgba(100%, 0, 0, 1)"), None);
    assert_eq!(
        serialize_css_color("rgb(100%, 0, 0"),
        None,
        "auto-closing must happen before the mixed-channel check"
    );
    // Negative controls: consistent forms remain valid.
    assert!(serialize_css_color("rgb(255, 0, 0)").is_some());
    assert!(serialize_css_color("rgba(100%, 0%, 0%, 1)").is_some());
}
