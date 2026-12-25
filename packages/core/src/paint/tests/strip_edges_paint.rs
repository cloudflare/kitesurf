// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A full-width fill must reach both edges of the frame: no tile column at either end may be skipped.

use crate::paint::scene_replay::SceneRasterizer;
use crate::paint::screenshot::ks_render_html_to_png;
use crate::DomHandle;

const STYLE: &str = "<style>html,body{margin:0}</style>";
const WIDTHS: [u32; 3] = [400, 1280, 1283];

fn frame(html: &str, width: u32, height: u32) -> Vec<u8> {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(width, height);
    dom.resolve_layout();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = SceneRasterizer::new();
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[8..].to_vec()
}

fn png_pixels(png: &[u8]) -> (u32, Vec<u8>) {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .expect("png info");
    let mut out = vec![0u8; decoder.output_buffer_size().unwrap()];
    let info = decoder.next_frame(&mut out).expect("png frame");
    out.truncate(info.buffer_size());
    (info.width, out)
}

fn pixel(row: &[u8], x: u32) -> [u8; 4] {
    let at = x as usize * 4;
    row[at..at + 4].try_into().unwrap()
}

fn edges(pixels: &[u8], width: u32, y: u32) -> Vec<[u8; 4]> {
    let row = &pixels[(y * width * 4) as usize..((y + 1) * width * 4) as usize];
    let last = width - 16..width;
    (0..16).chain(last).map(|x| pixel(row, x)).collect()
}

fn assert_edges(pixels: &[u8], width: u32, colour: [u8; 4], what: &str) {
    for (index, found) in edges(pixels, width, 20).into_iter().enumerate() {
        let x = if index < 16 {
            index as u32
        } else {
            width - 32 + index as u32
        };
        assert_eq!(found, colour, "{what} at x={x}, width {width}");
    }
}

fn pages() -> (String, String) {
    let empty = format!("<!DOCTYPE html>{STYLE}");
    let boxed = format!(
        "<!DOCTYPE html>{STYLE}\
         <div style=\"width:100%;height:100px;background:rgb(200,30,30)\"></div>"
    );
    (empty, boxed)
}

#[test]
fn a_scene_rasterized_frame_paints_both_edge_columns() {
    let (empty, boxed) = pages();
    for width in WIDTHS {
        let white = frame(&empty, width, 100);
        assert_edges(&white, width, [255, 255, 255, 255], "empty page");
        let red = frame(&boxed, width, 100);
        assert_edges(&red, width, [200, 30, 30, 255], "full-width box");
    }
}

#[test]
fn a_screenshot_png_paints_both_edge_columns() {
    let (empty, boxed) = pages();
    for width in WIDTHS {
        let (got, pixels) = png_pixels(&ks_render_html_to_png(
            &empty,
            "https://test.example/",
            width,
            100,
        ));
        assert_eq!(got, width);
        assert_edges(&pixels, width, [255, 255, 255, 255], "empty page png");
        let (got, pixels) = png_pixels(&ks_render_html_to_png(
            &boxed,
            "https://test.example/",
            width,
            100,
        ));
        assert_eq!(got, width);
        assert_edges(&pixels, width, [200, 30, 30, 255], "full-width box png");
    }
}
