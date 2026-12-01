// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rendered-pixel reproductions of the `/html/canvas` WPT cases that the
//! serialized-op path can express directly. Each test asserts the pixel (and
//! tolerance) the corresponding WPT file asserts.

#![cfg(test)]

use crate::paint::canvas2d::{CanvasRegistry, ResolvedImage};

fn no_images(_: u32) -> Option<ResolvedImage> {
    None
}

fn apply(reg: &mut CanvasRegistry, id: u32, ops: &str) {
    reg.apply_ops(id, ops, &mut no_images);
}

fn pixel(reg: &mut CanvasRegistry, id: u32, x: i32, y: i32) -> [u8; 4] {
    let data = reg.get_image_data(id, x as i64, y as i64, 1, 1);
    [data[0], data[1], data[2], data[3]]
}

fn assert_pixel(reg: &mut CanvasRegistry, x: i32, y: i32, expected: [u8; 4]) {
    let actual = pixel(reg, 1, x, y);
    assert_eq!(actual, expected, "pixel ({x},{y})");
}

fn assert_pixel_approx(
    reg: &mut CanvasRegistry,
    x: i32,
    y: i32,
    expected: [u8; 4],
    tolerance: i32,
) {
    let actual = pixel(reg, 1, x, y);
    for channel in 0..4 {
        let delta = actual[channel] as i32 - expected[channel] as i32;
        assert!(
            delta.abs() <= tolerance,
            "pixel ({x},{y}) = {actual:?}, expected {expected:?} +/- {tolerance}"
        );
    }
}

// ---------------------------------------------------------------------------
// Gradients
// ---------------------------------------------------------------------------

#[test]
fn gradient_interpolates_in_straight_alpha_space() {
    // WPT 2d.gradient.interpolate.coloralpha: transparent yellow to opaque
    // blue interpolated without premultiplying leaks the yellow through.
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[100,50]},
            {"o":"fillStyle","g":{"k":"linear","v":[0,0,100,0],
                "stops":[[0,"rgba(255,255,0,0)"],[1,"rgba(0,0,255,1)"]]}},
            {"o":"fillRect","a":[0,0,100,50]}
        ]"##,
    );
    assert_pixel_approx(&mut reg, 25, 25, [190, 190, 65, 65], 3);
    assert_pixel_approx(&mut reg, 50, 25, [126, 126, 128, 128], 3);
    assert_pixel_approx(&mut reg, 75, 25, [62, 62, 192, 192], 3);
}

#[test]
fn conic_gradient_honours_a_positive_rotation() {
    // WPT 2d.gradient.conic.positive.rotation.
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[100,50]},
            {"o":"fillStyle","g":{"k":"conic","v":[4.71238898038469,50,25],
                "stops":[[0,"#f00"],[0.25,"#0f0"],[0.5,"#0f0"],[0.75,"#f00"]]}},
            {"o":"fillRect","a":[0,0,100,50]}
        ]"##,
    );
    assert_pixel(&mut reg, 25, 15, [255, 0, 0, 255]);
    assert_pixel(&mut reg, 75, 40, [0, 255, 0, 255]);
}

// ---------------------------------------------------------------------------
// Line joins
// ---------------------------------------------------------------------------

#[test]
fn a_round_join_covers_its_outer_quadrant_only() {
    // WPT 2d.line.join.round, second half. The round join must reach (86,14)
    // and (86,13) but not (88,12); the green arc r=11 then covers the join.
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[100,50]},
            {"o":"fillStyle","g":{"k":"color","c":"#0f0"}},
            {"o":"fillRect","a":[0,0,100,50]},
            {"o":"lineJoin","s":"round"},
            {"o":"lineWidth","a":[20]},
            {"o":"strokeStyle","g":{"k":"color","c":"#f00"}},
            {"o":"beginPath"},
            {"o":"moveTo","a":[60,20]},
            {"o":"lineTo","a":[80,20]},
            {"o":"lineTo","a":[80,40]},
            {"o":"stroke"}
        ]"##,
    );
    assert_pixel(&mut reg, 86, 14, [255, 0, 0, 255]);
    assert_pixel(&mut reg, 86, 13, [255, 0, 0, 255]);
    assert_pixel(&mut reg, 88, 12, [0, 255, 0, 255]);
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"fillStyle","g":{"k":"color","c":"#0f0"}},
            {"o":"fillRect","a":[60,10,20,20]},
            {"o":"fillRect","a":[70,20,20,20]},
            {"o":"beginPath"},
            {"o":"moveTo","a":[80,20]},
            {"o":"arc","a":[80,20,11,0,6.283185307179586,1]},
            {"o":"fill"}
        ]"##,
    );
    assert_pixel(&mut reg, 86, 14, [0, 255, 0, 255]);
    assert_pixel(&mut reg, 86, 13, [0, 255, 0, 255]);
    assert_pixel(&mut reg, 88, 12, [0, 255, 0, 255]);
}

// ---------------------------------------------------------------------------
// Arc angle wrapping
// ---------------------------------------------------------------------------

#[test]
fn arc_wraps_a_sweep_past_a_full_turn_in_the_other_direction() {
    // WPT 2d.path.arc.angle.3: an anticlockwise arc whose end is more than a
    // turn past its start wraps modulo 2*PI and leaves the (50,25) gap green.
    let a0 = 512.5 * std::f64::consts::PI;
    let a1 = 1023.0 * std::f64::consts::PI;
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        &format!(
            r##"[
                {{"o":"resize","a":[100,50]}},
                {{"o":"fillStyle","g":{{"k":"color","c":"#0f0"}}}},
                {{"o":"fillRect","a":[0,0,100,50]}},
                {{"o":"fillStyle","g":{{"k":"color","c":"#f00"}}}},
                {{"o":"beginPath"}},
                {{"o":"moveTo","a":[100,0]}},
                {{"o":"arc","a":[100,0,150,{a0},{a1},1]}},
                {{"o":"fill"}}
            ]"##
        ),
    );
    assert_pixel(&mut reg, 50, 25, [0, 255, 0, 255]);
}

#[test]
fn arc_wraps_a_clockwise_sweep_past_a_full_turn() {
    // WPT 2d.path.arc.angle.5: the clockwise mirror of angle.3.
    let a0 = 1023.0 * std::f64::consts::PI;
    let a1 = 512.5 * std::f64::consts::PI;
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        &format!(
            r##"[
                {{"o":"resize","a":[100,50]}},
                {{"o":"fillStyle","g":{{"k":"color","c":"#0f0"}}}},
                {{"o":"fillRect","a":[0,0,100,50]}},
                {{"o":"fillStyle","g":{{"k":"color","c":"#f00"}}}},
                {{"o":"beginPath"}},
                {{"o":"moveTo","a":[100,0]}},
                {{"o":"arc","a":[100,0,150,{a0},{a1},0]}},
                {{"o":"fill"}}
            ]"##
        ),
    );
    assert_pixel(&mut reg, 50, 25, [0, 255, 0, 255]);
}

#[test]
fn arc_draws_a_full_circle_for_an_anticlockwise_sweep_past_a_full_turn() {
    // WPT 2d.path.arc.angle.6: an anticlockwise sweep of more than a turn in
    // its own direction is a full circle, so every corner is covered.
    let a0 = 1023.0 * std::f64::consts::PI;
    let a1 = 512.5 * std::f64::consts::PI;
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        &format!(
            r##"[
                {{"o":"resize","a":[100,50]}},
                {{"o":"fillStyle","g":{{"k":"color","c":"#f00"}}}},
                {{"o":"fillRect","a":[0,0,100,50]}},
                {{"o":"fillStyle","g":{{"k":"color","c":"#0f0"}}}},
                {{"o":"beginPath"}},
                {{"o":"moveTo","a":[50,25]}},
                {{"o":"arc","a":[50,25,60,{a0},{a1},1]}},
                {{"o":"fill"}}
            ]"##
        ),
    );
    for (x, y) in [(1, 1), (98, 1), (1, 48), (98, 48)] {
        assert_pixel(&mut reg, x, y, [0, 255, 0, 255]);
    }
}

// ---------------------------------------------------------------------------
// arcTo under a non-identity transform
// ---------------------------------------------------------------------------

#[test]
fn arc_to_scale_follows_the_transformed_corner() {
    // WPT 2d.path.arcTo.scale: the corner arc is an ellipse after the
    // 0.1x1 scale, and the filled path must still cover the whole canvas.
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[100,50]},
            {"o":"fillStyle","g":{"k":"color","c":"#f00"}},
            {"o":"fillRect","a":[0,0,100,50]},
            {"o":"fillStyle","g":{"k":"color","c":"#0f0"}},
            {"o":"beginPath"},
            {"o":"moveTo","a":[0,50]},
            {"o":"translate","a":[100,0]},
            {"o":"scale","a":[0.1,1]},
            {"o":"arcTo","a":[50,50,50,0,50]},
            {"o":"lineTo","a":[-1000,0]},
            {"o":"fill"}
        ]"##,
    );
    for (x, y) in [
        (0, 0),
        (50, 0),
        (99, 0),
        (0, 25),
        (50, 25),
        (99, 25),
        (0, 49),
        (50, 49),
        (99, 49),
    ] {
        assert_pixel(&mut reg, x, y, [0, 255, 0, 255]);
    }
}

#[test]
fn arc_to_transformation_joins_the_last_subpath_point() {
    // WPT 2d.path.arcTo.transformation.
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[100,50]},
            {"o":"fillStyle","g":{"k":"color","c":"#f00"}},
            {"o":"fillRect","a":[0,0,100,50]},
            {"o":"fillStyle","g":{"k":"color","c":"#0f0"}},
            {"o":"beginPath"},
            {"o":"moveTo","a":[0,50]},
            {"o":"translate","a":[100,0]},
            {"o":"arcTo","a":[50,50,50,0,50]},
            {"o":"lineTo","a":[-100,0]},
            {"o":"fill"}
        ]"##,
    );
    for (x, y) in [
        (0, 0),
        (50, 0),
        (99, 0),
        (0, 25),
        (50, 25),
        (99, 25),
        (0, 49),
        (50, 49),
        (99, 49),
    ] {
        assert_pixel(&mut reg, x, y, [0, 255, 0, 255]);
    }
}

#[test]
fn arc_to_curve2_curves_in_the_corner() {
    // WPT 2d.path.arcTo.shape.curve2: the green stroke follows the red arc
    // reference, so the listed pixels must be green.
    let mut reg = CanvasRegistry::default();
    apply(
        &mut reg,
        1,
        r##"[
            {"o":"resize","a":[100,50]},
            {"o":"fillStyle","g":{"k":"color","c":"#0f0"}},
            {"o":"fillRect","a":[0,0,100,50]},
            {"o":"fillStyle","g":{"k":"color","c":"#f00"}},
            {"o":"beginPath"},
            {"o":"rect","a":[10,20,45,10]},
            {"o":"moveTo","a":[80,45]},
            {"o":"arc","a":[55,45,23.5,0,-1.5707963267948966,1]},
            {"o":"arc","a":[55,45,16.5,-1.5707963267948966,0,0]},
            {"o":"fill"},
            {"o":"strokeStyle","g":{"k":"color","c":"#0f0"}},
            {"o":"lineWidth","a":[10]},
            {"o":"beginPath"},
            {"o":"moveTo","a":[10,25]},
            {"o":"arcTo","a":[75,25,75,60,20]},
            {"o":"stroke"}
        ]"##,
    );
    for (x, y) in [
        (50, 25),
        (55, 19),
        (55, 20),
        (55, 21),
        (64, 22),
        (65, 21),
        (72, 28),
        (73, 27),
        (78, 36),
        (79, 35),
        (80, 44),
        (80, 45),
        (80, 46),
    ] {
        assert_pixel(&mut reg, x, y, [0, 255, 0, 255]);
    }
}
