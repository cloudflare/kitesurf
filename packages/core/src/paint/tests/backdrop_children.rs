// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Backdrop filters leave descendants unclipped, compose with filters, and column rules snap.

fn decode_png(png: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(std::io::Cursor::new(png));
    let mut reader = decoder.read_info().expect("png info");
    let mut pixels = vec![0u8; reader.output_buffer_size().expect("pixel buffer size")];
    let info = reader.next_frame(&mut pixels).expect("png frame");
    pixels.truncate(info.line_size * info.height as usize);
    (info.width, info.height, pixels)
}

fn pixel_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let offset = ((y * width + x) * 4) as usize;
    [
        pixels[offset],
        pixels[offset + 1],
        pixels[offset + 2],
        pixels[offset + 3],
    ]
}

fn render(html: &str, width: u32, height: u32) -> (u32, Vec<u8>) {
    let dom = crate::DomHandle::new(html, "https://test.example/");
    dom.set_viewport(width, height);
    dom.resolve_layout();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let rasterizer = crate::paint::scene_replay::SceneRasterizer::new();
    let png = rasterizer.rasterize(&scene, "png", 90, false);
    let (w, _, pixels) = decode_png(&png);
    (w, pixels)
}

#[test]
fn backdrop_filter_does_not_clip_overflowing_children() {
    let html = r##"<!doctype html><style>body{margin:0}div{position:absolute}</style>
      <div style="top:100px;left:0;width:200px;height:100px;backdrop-filter:invert(1)">
        <div style="top:50px;left:10px;width:40px;height:100px;border:2px solid red;box-sizing:border-box"></div>
      </div>"##;
    let (w, pixels) = render(html, 200, 300);
    for y in [160, 220] {
        let p = pixel_at(&pixels, w, 11, y);
        assert_eq!(
            p,
            [255, 0, 0, 255],
            "child border at (11,{y}) must stay red outside the parent's border box; got {p:?}"
        );
    }

    let control = r##"<!doctype html><style>body{margin:0}div{position:absolute}</style>
      <div style="top:0;left:0;width:200px;height:200px;background:#00ff00"></div>
      <div style="top:0;left:0;width:200px;height:100px;backdrop-filter:invert(1)"></div>"##;
    let (w, pixels) = render(control, 200, 200);
    let inside = pixel_at(&pixels, w, 80, 80);
    assert_eq!(
        inside,
        [255, 0, 255, 255],
        "backdrop inside the parent must still be inverted to magenta; got {inside:?}"
    );
    let outside = pixel_at(&pixels, w, 80, 150);
    assert_eq!(
        outside,
        [0, 255, 0, 255],
        "backdrop outside the parent must stay green; got {outside:?}"
    );
}

#[test]
fn backdrop_filter_and_filter_apply_filter_to_composited_result() {
    let html = r##"<!DOCTYPE html>
      <div class="container">
        <div class="orangebox"></div>
        <div class="bluebox blur blur-bd"></div>
      </div>
      <style>
        div { position: absolute; width: 100px; height: 100px; }
        .container { width: 200px; height: 200px; top: 50px; position: absolute; }
        .blur { filter: invert(1); }
        .blur-bd { backdrop-filter: blur(10px); }
        .orangebox { left: 10px; top: 50px; background: green; }
        .bluebox { left: 60px; top: 110px; background: #00ff0055; }
      </style>"##;
    let (w, pixels) = render(html, 300, 300);
    let overlap = pixel_at(&pixels, w, 70, 162);
    assert_eq!(
        overlap,
        [255, 85, 255, 255],
        "overlap of green box and filtered element must be (255,85,255); got {overlap:?}"
    );
    let outside = pixel_at(&pixels, w, 160, 250);
    assert_eq!(
        outside,
        [85, 0, 85, 255],
        "filtered element outside the green box must be (85,0,85); got {outside:?}"
    );
    let alone = pixel_at(&pixels, w, 30, 130);
    assert_eq!(
        alone,
        [0, 128, 0, 255],
        "green box alone must stay (0,128,0); got {alone:?}"
    );
}

#[test]
fn backdrop_filter_reference_page_is_unchanged() {
    let html = r##"<!DOCTYPE html>
      <div class="container">
        <div class="orangebox"></div>
        <div class="bluebox blur-bd"></div>
        <div class="invert"></div>
      </div>
      <style>
        div { position: absolute; width: 100px; height: 100px; }
        .container { width: 200px; height: 200px; top: 50px; position: absolute; }
        .blur-bd { backdrop-filter: blur(10px); }
        .orangebox { left: 10px; top: 50px; background: green; }
        .bluebox { left: 60px; top: 110px; background: #00ff0055; }
        .invert { left: 60px; top: 110px; background: transparent; backdrop-filter: invert(1); }
      </style>"##;
    let (w, pixels) = render(html, 300, 300);
    let overlap = pixel_at(&pixels, w, 70, 162);
    assert_eq!(
        overlap,
        [255, 85, 255, 255],
        "reference overlap must stay (255,85,255); got {overlap:?}"
    );
    let outside = pixel_at(&pixels, w, 160, 250);
    assert_eq!(
        outside,
        [85, 0, 85, 255],
        "reference outside the green box must stay (85,0,85); got {outside:?}"
    );
    let alone = pixel_at(&pixels, w, 30, 130);
    assert_eq!(
        alone,
        [0, 128, 0, 255],
        "reference green box alone must stay (0,128,0); got {alone:?}"
    );
}

#[test]
fn filter_without_backdrop_filter_inverts_element_only() {
    let html = r##"<!doctype html><style>
      body { margin: 0; background: #ffffff; }
      div {
        position: absolute; top: 0; left: 0; width: 100px; height: 100px;
        background: rgb(0, 128, 0); filter: invert(1);
      }
    </style><div></div>"##;
    let (w, pixels) = render(html, 200, 100);
    let inside = pixel_at(&pixels, w, 50, 50);
    assert_eq!(
        inside,
        [255, 127, 255, 255],
        "filter alone must invert the element to (255,127,255); got {inside:?}"
    );
    let outside = pixel_at(&pixels, w, 150, 50);
    assert_eq!(
        outside,
        [255, 255, 255, 255],
        "filter alone must leave the page background white; got {outside:?}"
    );
}

#[test]
fn column_rules_snap_to_whole_pixels() {
    let html = r##"<!doctype html><style>body{margin:0}</style>
      <div style="columns:8;column-fill:auto;column-gap:5px;column-rule:5px solid green;width:100px;height:100px;background:red">
        <div style="height:800px;background:green"></div>
      </div>"##;
    let (w, pixels) = render(html, 100, 100);
    for y in 0..100 {
        for x in 0..100 {
            let p = pixel_at(&pixels, w, x, y);
            assert_eq!(
                p,
                [0, 128, 0, 255],
                "column rule box pixel ({x},{y}) must be (0,128,0); got {p:?}"
            );
        }
    }
}
