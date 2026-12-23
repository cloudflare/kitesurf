// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Gradient stop offsets map onto the window the ramp repeats over.

use crate::DomHandle;

fn pixels(width: u32, height: u32, background: &str) -> Vec<u8> {
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}\
         div{{width:{width}px;height:{height}px;background:{background}}}</style><div></div>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(width, height);
    dom.resolve_layout();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (width * height * 4) as usize..].to_vec()
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let index = ((y * width + x) * 4) as usize;
    [
        pixels[index],
        pixels[index + 1],
        pixels[index + 2],
        pixels[index + 3],
    ]
}

#[test]
fn a_stop_past_the_box_end_keeps_its_position() {
    let px = pixels(60, 60, "linear-gradient(red 10px, blue 90px)");
    let at = pixel(&px, 60, 30, 54);
    assert!(at[0].abs_diff(113) <= 2, "red at y=54: {}", at[0]);
    assert_eq!(at[1], 0);
    assert!(at[2].abs_diff(141) <= 2, "blue at y=54: {}", at[2]);
}

#[test]
fn a_repeating_linear_gradient_repeats_its_stops() {
    let px = pixels(
        20,
        100,
        "repeating-linear-gradient(to bottom, red 0 10px, blue 10px 20px)",
    );
    let blue = |y| pixel(&px, 20, 10, y)[2];
    assert!(blue(4) < 8, "y=4 is red: {}", blue(4));
    assert!(blue(12) > 247, "y=12 is blue: {}", blue(12));
    assert!(blue(20) < 8, "y=20 is red: {}", blue(20));
    assert!(blue(34) > 247, "y=34 is blue: {}", blue(34));
}

#[test]
fn a_repeating_radial_gradient_repeats_its_stops() {
    let px = pixels(
        20,
        100,
        "repeating-radial-gradient(circle, red 0 3px, blue 3px 6px)",
    );
    let at = |y| pixel(&px, 20, 10, y);
    assert!(at(54)[2] > 247, "4.5px out is blue: {:?}", at(54));
    assert!(at(58)[2] < 8, "8.5px out is red: {:?}", at(58));
}
