// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A cloned box decoration keeps its block-end border in every column fragment.

use crate::DomHandle;

const WIDTH: u32 = 600;
const HEIGHT: u32 = 125;

fn pixels(break_value: &str) -> Vec<u8> {
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}\
         .c{{width:600px;height:125px;column-count:3;column-gap:16px}}\
         .k{{height:300px;border-bottom:25px solid #008000;box-decoration-break:{break_value}}}\
         </style><div class=c><div class=k></div></div>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (WIDTH * HEIGHT * 4) as usize..].to_vec()
}

fn is_green(pixels: &[u8], x: u32, y: u32) -> bool {
    let index = ((y * WIDTH + x) * 4) as usize;
    pixels[index] < 64 && pixels[index + 1] > 96 && pixels[index + 2] < 64
}

fn first_green_row(pixels: &[u8], x: u32) -> Option<u32> {
    (0..HEIGHT).find(|&y| is_green(pixels, x, y))
}

#[test]
fn clone_paints_the_block_end_border_in_every_column() {
    let px = pixels("clone");
    for x in [90, 300, 500] {
        assert!(first_green_row(&px, x).is_some(), "column at {x}");
    }
}

#[test]
fn slice_paints_the_block_end_border_only_in_the_last_column() {
    let px = pixels("slice");
    assert_eq!(first_green_row(&px, 90), None, "column 1");
    assert_eq!(first_green_row(&px, 300), None, "column 2");
    assert!(first_green_row(&px, 500).is_some(), "column 3");
}
