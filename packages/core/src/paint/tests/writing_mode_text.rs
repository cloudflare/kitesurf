// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Text in a vertical writing mode is shaped horizontally and rotated
// into the physical block axis at paint time. These tests pin the glyph box:
// a run that occupies a tall narrow box must paint tall and narrow, and the
// first line must sit on the writing mode's block-start edge.

fn render_rgba(html: &str, width: u32, height: u32) -> (Vec<u8>, usize) {
    let png = crate::paint::screenshot::ks_render_html_to_png(
        html,
        "https://test.example/",
        width,
        height,
    );
    let decoder = png::Decoder::new(std::io::Cursor::new(&png[..]));
    let mut reader = decoder.read_info().expect("png info");
    let mut pixels = vec![0u8; reader.output_buffer_size().expect("pixel buffer size")];
    let info = reader.next_frame(&mut pixels).expect("png frame");
    pixels.truncate(info.line_size * info.height as usize);
    (pixels, info.line_size)
}

/// Bounding box `(x0, y0, x1, y1)` of the red glyph pixels.
fn red_bounds(pixels: &[u8], row_len: usize) -> (u32, u32, u32, u32) {
    let mut bounds: Option<(u32, u32, u32, u32)> = None;
    for (y, row) in pixels.chunks_exact(row_len).enumerate() {
        for (x, pixel) in row.chunks_exact(4).enumerate() {
            if pixel[0] > 200 && pixel[1] < 80 && pixel[2] < 80 {
                let (x, y) = (x as u32, y as u32);
                bounds = Some(match bounds {
                    None => (x, y, x, y),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
                });
            }
        }
    }
    bounds.expect("the glyphs painted no red pixels")
}

fn vertical_html(writing_mode: &str) -> String {
    format!(
        r#"<!doctype html><html><head><style>
          html, body {{ margin: 0; background: #ffffff; }}
          #t {{
            writing-mode: {writing_mode};
            font: 40px/1 monospace;
            color: rgb(255, 0, 0);
            width: 60px;
            height: 200px;
          }}
        </style></head><body><div id="t">MMMM</div></body></html>"#
    )
}

/// Bounding box `(x0, y0, x1, y1)` of the green glyph pixels.
fn green_bounds(pixels: &[u8], row_len: usize) -> (u32, u32, u32, u32) {
    let mut bounds: Option<(u32, u32, u32, u32)> = None;
    for (y, row) in pixels.chunks_exact(row_len).enumerate() {
        for (x, pixel) in row.chunks_exact(4).enumerate() {
            if pixel[1] > 150 && pixel[0] < 80 && pixel[2] < 80 {
                let (x, y) = (x as u32, y as u32);
                bounds = Some(match bounds {
                    None => (x, y, x, y),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
                });
            }
        }
    }
    bounds.expect("the glyphs painted no green pixels")
}

fn vertical_clip_html(clip: &str) -> String {
    format!(
        r#"<!doctype html><html><head><style>
          html, body {{ margin: 0; background: #ffffff; }}
          #t {{
            writing-mode: vertical-rl;
            font: 40px/1 monospace;
            color: transparent;
            background: rgb(0, 200, 0);
            {clip}
            width: 60px;
            height: 200px;
          }}
        </style></head><body><div id="t">MMMM</div></body></html>"#
    )
}

#[test]
fn vertical_background_clip_text_paints_green_glyphs() {
    let (pixels, row_len) = render_rgba(
        &vertical_clip_html("background-clip: text; -webkit-background-clip: text;"),
        100,
        240,
    );
    let (x0, y0, x1, y1) = green_bounds(&pixels, row_len);
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);

    assert!(
        h > w * 2,
        "the clipped background must follow the rotated glyphs; green box was {w}x{h}"
    );
    assert!(
        y1 < 200,
        "the clipped background must stay inside the box's inline extent; bottom was {y1}"
    );
    assert!(
        x0 >= 20 && x1 < 60,
        "the clipped background must sit on the block-start (right) edge; green box was x {x0}..{x1} at y {y0}..{y1}"
    );
}

// Negative control: without the clip the same background fills the whole
// vertical box, so the glyph-box assertions above detect the mask, not the fill.
#[test]
fn vertical_solid_background_fills_the_box() {
    let (pixels, row_len) = render_rgba(
        &vertical_clip_html("background-clip: border-box;"),
        100,
        240,
    );
    let (x0, y0, x1, y1) = green_bounds(&pixels, row_len);
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);

    assert!(
        w > 40 && h > 150,
        "an unclipped background fills the vertical box; green box was {w}x{h} at ({x0},{y0})"
    );
}

#[test]
fn horizontal_text_keeps_its_wide_short_glyph_box() {
    let html = r#"<!doctype html><html><head><style>
      html, body { margin: 0; background: #ffffff; }
      #t { font: 40px/1 monospace; color: rgb(255, 0, 0); width: 200px; height: 60px; }
    </style></head><body><div id="t">MMMM</div></body></html>"#;
    let (pixels, row_len) = render_rgba(html, 240, 100);
    let (x0, y0, x1, y1) = red_bounds(&pixels, row_len);
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);

    assert!(
        w > h * 2,
        "horizontal text must stay wide and short; glyph box was {w}x{h}"
    );
    assert!(
        y1 < 60 && x1 < 200,
        "horizontal text must stay in its box; glyph box was ({x0},{y0})-({x1},{y1})"
    );
}

#[test]
fn vertical_rl_text_is_rotated_onto_the_right_edge() {
    let (pixels, row_len) = render_rgba(&vertical_html("vertical-rl"), 100, 240);
    let (x0, y0, x1, y1) = red_bounds(&pixels, row_len);
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);

    assert!(
        h > w * 2,
        "vertical-rl text must run down the inline axis; glyph box was {w}x{h}"
    );
    assert!(
        y1 < 200,
        "vertical-rl text must stay inside the box's inline extent; bottom was {y1}"
    );
    assert!(
        x0 >= 20 && x1 < 60,
        "vertical-rl's first line sits on the right (block-start); glyph box was x {x0}..{x1}"
    );
}

#[test]
fn vertical_lr_text_is_rotated_onto_the_left_edge() {
    let (pixels, row_len) = render_rgba(&vertical_html("vertical-lr"), 100, 240);
    let (x0, y0, x1, y1) = red_bounds(&pixels, row_len);
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);

    assert!(
        h > w * 2,
        "vertical-lr text must run down the inline axis; glyph box was {w}x{h}"
    );
    assert!(
        y1 < 200,
        "vertical-lr text must stay inside the box's inline extent; bottom was {y1}"
    );
    assert!(
        x0 < 20 && x1 <= 40,
        "vertical-lr's first line sits on the left (block-start); glyph box was x {x0}..{x1}"
    );
}

#[test]
fn anonymous_block_inherits_the_vertical_writing_mode() {
    // The loose text is wrapped in an anonymous block, so the inline root is
    // generated rather than an element the author wrote.
    let html = r#"<!doctype html><html><head><style>
      html, body { margin: 0; background: #ffffff; }
      #t {
        writing-mode: vertical-rl;
        font: 40px/1 monospace;
        color: rgb(255, 0, 0);
        width: 60px;
        height: 200px;
      }
    </style></head><body><div id="t">MMMM<div style="height: 0"></div></div></body></html>"#;
    let (pixels, row_len) = render_rgba(html, 100, 240);
    let (x0, y0, x1, y1) = red_bounds(&pixels, row_len);
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);

    assert!(
        h > w * 2,
        "an anonymous block's text must still rotate; glyph box was {w}x{h}"
    );
    assert!(
        x0 >= 20 && x1 < 60 && y1 < 200,
        "anonymous block text must land in its vertical box; glyph box was ({x0},{y0})-({x1},{y1})"
    );
}

#[test]
fn rotated_letters_share_the_baseline_of_their_line() {
    let page = |line_height: u32| {
        format!(
            "<!DOCTYPE html><body style='margin:0'><div style='writing-mode:vertical-lr;\
             margin:40px;color:rgb(255,0,0);font:16px/{line_height}px serif'>FAIL</div>"
        )
    };
    let (pixels, row) = render_rgba(&page(22), 200, 200);
    let (x0, _, x1, _) = red_bounds(&pixels, row);
    assert_eq!((x0, x1), (45, 56));
    let (pixels, row) = render_rgba(&page(40), 200, 200);
    let (x0, _, x1, _) = red_bounds(&pixels, row);
    assert_eq!((x0, x1), (54, 65));
}

#[test]
fn a_decoration_reaches_text_in_in_flow_flex_and_grid_items() {
    let is_underlined = |inner: &str| {
        let page = format!(
            "<!DOCTYPE html><body style='margin:0;font:40px/60px monospace;color:transparent'>\
             <div style='text-decoration:underline rgb(0,0,255)'>{inner}</div>"
        );
        let (pixels, _) = render_rgba(&page, 200, 100);
        pixels
            .chunks_exact(4)
            .any(|pixel| pixel[2] > 200 && pixel[0] < 80)
    };
    assert!(is_underlined("<div style='display:grid'>x</div>"));
    assert!(is_underlined(
        "<div style='display:flex'><div>x</div></div>"
    ));
    assert!(is_underlined("<div style='display:flow-root'>x</div>"));
    assert!(!is_underlined("<div style='display:inline-grid'>x</div>"));
    assert!(!is_underlined("<div style='float:left'>x</div>"));
}

#[test]
fn the_opacity_of_an_item_container_applies_once() {
    let page = |display: &str| {
        format!(
            "<!DOCTYPE html><body style='margin:0;font:80px/90px monospace'>\
             <div style='display:{display};opacity:.5'>M</div>"
        )
    };
    let darkest = |display: &str| {
        let (pixels, _) = render_rgba(&page(display), 100, 100);
        pixels.chunks_exact(4).map(|pixel| pixel[0]).min()
    };
    assert_eq!(darkest("grid"), darkest("block"));
    assert_eq!(darkest("flex"), darkest("block"));
}
