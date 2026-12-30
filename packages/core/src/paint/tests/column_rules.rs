// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Column rules paint between neighbouring columns with content, including overflow columns,
// follow the box's own scroll offset, and clip to its overflow.

use crate::test_support::query_selector_id;

const BASE: &str = "<!DOCTYPE html><style>body{margin:0}</style>";

fn decode_rgba(png: &[u8]) -> (Vec<u8>, usize) {
    let decoder = png::Decoder::new(std::io::Cursor::new(png));
    let mut reader = decoder.read_info().expect("png info");
    let mut pixels = vec![0u8; reader.output_buffer_size().expect("pixel buffer size")];
    let info = reader.next_frame(&mut pixels).expect("png frame");
    pixels.truncate(info.line_size * info.height as usize);
    (pixels, info.line_size)
}

fn render(
    html: &str,
    width: u32,
    height: u32,
    scroll: Option<(&str, f64, f64)>,
) -> (Vec<u8>, usize) {
    let dom = crate::DomHandle::new(html, "https://test.example/");
    dom.set_viewport(width, height);
    dom.resolve_layout();
    if let Some((selector, x, y)) = scroll {
        let handle = query_selector_id(&dom, selector);
        let node = dom.resolve_node_id(handle).expect("node");
        let doc_ref = dom.doc_for_test();
        let mut doc = doc_ref.borrow_mut();
        let fragment = doc
            .layout
            .fragments()
            .fragments_for_node(node)
            .first()
            .copied()
            .expect("node fragment");
        doc.layout.scroll_mut().set(
            fragment,
            wave_layout::geometry::PhysicalPoint {
                x: x as f32,
                y: y as f32,
            },
        );
    }
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let rasterizer = crate::paint::scene_replay::SceneRasterizer::new();
    let png = rasterizer.rasterize(&scene, "png", 90, false);
    decode_rgba(&png)
}

fn is_black(pixels: &[u8], line_size: usize, x: usize, y: usize) -> bool {
    let i = y * line_size + x * 4;
    pixels[i] < 32 && pixels[i + 1] < 32 && pixels[i + 2] < 32
}

fn is_white(pixels: &[u8], line_size: usize, x: usize, y: usize) -> bool {
    let i = y * line_size + x * 4;
    pixels[i] > 223 && pixels[i + 1] > 223 && pixels[i + 2] > 223
}

const OVERFLOW_PAGE: &str = "<div id=m style=\"columns:2;column-gap:110px;column-rule:100px solid black;height:100px;overflow:hidden;width:800px\"><div style=\"height:600px\"></div></div>";

#[test]
fn column_rules_follow_the_boxes_scroll_offset() {
    let html = format!("{BASE}{OVERFLOW_PAGE}");
    let (pixels, line_size) = render(&html, 800, 100, Some(("#m", 200.0, 0.0)));
    assert!(
        is_black(&pixels, line_size, 200, 50),
        "(200,50) must be a rule"
    );
    assert!(
        is_white(&pixels, line_size, 350, 50),
        "(350,50) must be white"
    );
    assert!(
        is_black(&pixels, line_size, 655, 50),
        "(655,50) must be a rule"
    );
    assert!(
        is_white(&pixels, line_size, 560, 50),
        "(560,50) must be white"
    );
}

#[test]
fn column_rules_paint_between_overflow_columns() {
    let html = format!("{BASE}{OVERFLOW_PAGE}");
    let (pixels, line_size) = render(&html, 800, 100, None);
    assert!(
        is_black(&pixels, line_size, 400, 50),
        "(400,50) must be a rule"
    );
    assert!(
        is_white(&pixels, line_size, 300, 50),
        "(300,50) must be white"
    );
    assert!(
        is_white(&pixels, line_size, 500, 50),
        "(500,50) must be white"
    );
}

#[test]
fn no_column_rule_between_columns_without_content() {
    let html = format!(
        "{BASE}<div style=\"columns:2;column-gap:20px;column-rule:10px solid black;\
         width:220px;height:50px;column-fill:auto\"><div style=\"height:40px\"></div></div>"
    );
    let (pixels, line_size) = render(&html, 220, 50, None);
    assert!(
        is_white(&pixels, line_size, 110, 20),
        "(110,20) must be white"
    );
}
