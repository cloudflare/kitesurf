// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A border image replaces the border styles and slices its source into nine regions.

use crate::DomHandle;

const WIDTH: u32 = 800;
const HEIGHT: u32 = 600;
/// An image that is made larger blends a little with the slice beside it.
const TOLERANCE: u8 = 26;
const STRIPES_4X4: &str = concat!(
    "iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAYAAACp8Z5+AAAAIklEQVR4nGP4z8Dw/z8Q/QdT",
    "INgAJBgguAEsiC6ApANMAgB0TiLgF/GNsgAAAABJRU5ErkJggg=="
);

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

fn assert_rgb(pixels: &[u8], x: u32, y: u32, want: [u8; 3], label: &str) {
    let got = pixel(pixels, x, y);
    assert!(
        got[0].abs_diff(want[0]) <= TOLERANCE
            && got[1].abs_diff(want[1]) <= TOLERANCE
            && got[2].abs_diff(want[2]) <= TOLERANCE,
        "{label} at ({x},{y}): got {:?}, want {want:?}",
        &got[..3]
    );
}

#[test]
fn a_gradient_border_image_slices_and_stretches_its_regions() {
    let html = "<!DOCTYPE html><style>html,body{margin:0}\
         div{width:90px;height:40px;border:10px solid;\
         border-image:linear-gradient(red,blue) 5}</style><div></div>";
    let px = pixels(html);
    assert_rgb(&px, 55, 5, [243, 0, 11], "top border");
    assert_rgb(&px, 55, 55, [9, 0, 245], "bottom border");
    assert_rgb(&px, 5, 30, [125, 0, 130], "left border");
    assert_rgb(&px, 105, 30, [125, 0, 131], "right border");
    assert_rgb(&px, 55, 30, [255, 255, 255], "center without fill");
    assert_rgb(&px, 55, 1, [252, 0, 3], "top border upper edge");
    assert_rgb(&px, 55, 9, [235, 0, 20], "top border lower edge");
}

#[test]
fn a_url_border_image_paints_each_slice_region() {
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}\
         div{{width:20px;height:20px;border:10px solid;\
         border-image:url(data:image/png;base64,{STRIPES_4X4}) 1}}</style><div></div>"
    );
    let px = pixels(&html);
    assert_rgb(&px, 5, 5, [255, 0, 0], "top-left corner");
    assert_rgb(&px, 20, 5, [255, 0, 255], "top edge");
    assert_rgb(&px, 35, 5, [0, 255, 0], "top-right corner");
    assert_rgb(&px, 5, 20, [255, 128, 0], "left edge");
    assert_rgb(&px, 20, 20, [255, 255, 255], "center without fill");
    assert_rgb(&px, 35, 20, [128, 0, 255], "right edge");
    assert_rgb(&px, 5, 35, [0, 0, 255], "bottom-left corner");
    assert_rgb(&px, 20, 35, [0, 255, 255], "bottom edge");
    assert_rgb(&px, 35, 35, [255, 255, 0], "bottom-right corner");
}

#[test]
fn a_border_image_outset_band_paints_with_the_border_box_offscreen() {
    let html = "<!DOCTYPE html><style>html,body{margin:0;background:white}\
        div{position:absolute;left:0;top:-60px;width:100px;height:20px;\
        border:10px solid transparent;border-image:linear-gradient(red,red) 1 fill;\
        border-image-outset:40px}</style><div></div>";
    let px = pixels(html);
    assert_rgb(&px, 50, 10, [255, 0, 0], "outset band");
    assert_rgb(&px, 50, 30, [255, 255, 255], "below the band");
}
