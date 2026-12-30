// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A spread box shadow keeps each corner's own shape instead of falling back to a round arc.

use crate::DomHandle;

const WIDTH: u32 = 800;
const HEIGHT: u32 = 600;

fn pixels(html: &str) -> Vec<u8> {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (WIDTH * HEIGHT * 4) as usize..].to_vec()
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let index = ((y * WIDTH + x) * 4) as usize;
    [
        pixels[index],
        pixels[index + 1],
        pixels[index + 2],
        pixels[index + 3],
    ]
}

fn is_white(pixels: &[u8], x: u32, y: u32) -> bool {
    pixel(pixels, x, y)[..3]
        .iter()
        .all(|channel| *channel > 240)
}

fn is_black(pixels: &[u8], x: u32, y: u32) -> bool {
    pixel(pixels, x, y)[..3].iter().all(|channel| *channel < 32)
}

/// The last column of `y` that is not background white.
fn last_non_white_x(pixels: &[u8], y: u32) -> u32 {
    (0..WIDTH)
        .rev()
        .find(|x| !is_white(pixels, *x, y))
        .unwrap_or(0)
}

fn close(got: u32, want: u32) -> bool {
    got.abs_diff(want) <= 1
}

fn box_page(corner_shapes: &str, extra_style: &str) -> String {
    format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}div{{position:absolute;left:100px;\
         top:100px;width:200px;height:100px;box-sizing:border-box;border-style:solid;\
         border-width:0;border-color:purple;background-color:yellow;\
         border-radius:0 100px 0 0 / 0 100px 0 0;{corner_shapes};\
         box-shadow:0px 0px 0px 30px black{extra_style}}}</style><body><div></div>"
    )
}

#[test]
fn mixed_corner_shapes_apply_to_the_spread_shadow() {
    let mixed = pixels(&box_page(
        "corner-top-left-shape:superellipse(1);corner-top-right-shape:superellipse(0);\
         corner-bottom-right-shape:superellipse(1);corner-bottom-left-shape:superellipse(1)",
        "",
    ));
    assert!(
        close(last_non_white_x(&mixed, 76), 219),
        "y=76 bevel edge at 219, got {}",
        last_non_white_x(&mixed, 76)
    );
    assert!(
        close(last_non_white_x(&mixed, 100), 243),
        "y=100 bevel edge at 243, got {}",
        last_non_white_x(&mixed, 100)
    );
    assert!(
        is_white(&mixed, 224, 76),
        "the bevel cuts the shadow at (224,76)"
    );

    let bevel = pixels(&box_page("corner-shape:superellipse(0)", ""));
    assert!(
        close(last_non_white_x(&bevel, 76), 219),
        "the all-bevel control keeps its contour at y=76, got {}",
        last_non_white_x(&bevel, 76)
    );
    assert!(
        close(last_non_white_x(&bevel, 100), 243),
        "the all-bevel control keeps its contour at y=100, got {}",
        last_non_white_x(&bevel, 100)
    );
    let differing = mixed
        .chunks_exact(4)
        .zip(bevel.chunks_exact(4))
        .filter(|(a, b)| {
            a[..3]
                .iter()
                .zip(b[..3].iter())
                .any(|(x, y)| x.abs_diff(*y) > 32)
        })
        .count();
    assert!(
        differing * 100 < (WIDTH * HEIGHT) as usize,
        "the mixed box and the all-bevel control differ only by antialias pixels, got {differing}"
    );

    let round = pixels(&box_page("corner-shape:superellipse(1)", ""));
    assert!(
        last_non_white_x(&round, 100) > 260,
        "an all-round box keeps its round arc, got {}",
        last_non_white_x(&round, 100)
    );
    assert!(!is_white(&round, 224, 76), "the round arc covers (224,76)");

    let notch_page = "<!DOCTYPE html><style>html,body{margin:0}div{position:absolute;\
        left:100px;top:100px;width:200px;height:100px;box-sizing:border-box;\
        border-style:solid;border-width:20px;border-color:purple;background-color:yellow;\
        border-radius:50px;corner-top-left-shape:superellipse(0);\
        corner-top-right-shape:superellipse(-Infinity);\
        corner-bottom-right-shape:superellipse(2);\
        corner-bottom-left-shape:superellipse(-1);\
        box-shadow:0px 0px 0px 20px black}</style><body><div></div>";
    let corners = pixels(notch_page);
    assert!(
        is_black(&corners, 267, 80),
        "the notch corner covers (267,80)"
    );
    assert!(
        is_white(&corners, 124, 86),
        "the bevel corner cuts (124,86)"
    );
}
