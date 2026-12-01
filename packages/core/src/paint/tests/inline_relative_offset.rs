// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `position: relative` on a non-atomic inline box moves its text with the box.
//! Text is painted from the inline root's shared layout, so an inline span's
//! relative insets are in no glyph position; paint has to apply them. The offsets
//! are physical, so a vertical mode maps them into the line's pre-rotation space.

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

fn horizontal(span_style: &str) -> String {
    format!(
        r#"<!doctype html><html><head><style>
          html, body {{ margin: 0; background: #ffffff; }}
          #c {{ font: 40px/1 monospace; width: 300px; height: 120px; }}
          #s {{ color: rgb(255, 0, 0); {span_style} }}
        </style></head><body><div id="c"><span id="s">X</span></div></body></html>"#
    )
}

fn vertical(span_style: &str) -> String {
    format!(
        r#"<!doctype html><html><head><style>
          html, body {{ margin: 0; background: #ffffff; }}
          #c {{ writing-mode: vertical-lr; font: 40px/1 monospace;
                inline-size: 200px; block-size: 300px; }}
          #s {{ color: rgb(255, 0, 0); {span_style} }}
        </style></head><body><div id="c"><span id="s">X</span></div></body></html>"#
    )
}

fn rtl(span_style: &str) -> String {
    format!(
        r#"<!doctype html><html><head><style>
          html, body {{ margin: 0; background: #ffffff; }}
          #c {{ direction: rtl; font: 40px/1 monospace; width: 300px; height: 120px; }}
          #s {{ color: rgb(255, 0, 0); {span_style} }}
        </style></head><body><div id="c"><span id="s">X</span></div></body></html>"#
    )
}

// CSS 2.2 §9.4.3: an over-constrained relative axis keeps `right` when the
// containing block's direction is `rtl`, so the glyphs move left by 60px.
#[test]
fn an_rtl_relative_inline_uses_its_right_inset_when_both_sides_are_set() {
    let (plain, row_len) = render_rgba(&rtl(""), 300, 150);
    let (shifted, shifted_row_len) = render_rgba(
        &rtl("position: relative; left: 20px; right: 60px;"),
        300,
        150,
    );
    let (px, py, _, _) = red_bounds(&plain, row_len);
    let (sx, sy, _, _) = red_bounds(&shifted, shifted_row_len);
    assert_eq!(
        (sx as i64 - px as i64, sy as i64 - py as i64),
        (-60, 0),
        "rtl keeps the right inset: plain ({px},{py}) shifted ({sx},{sy})"
    );
}

// Negative control: an `ltr` containing block still keeps `left`, so the RTL
// case above is not just picking the other inset unconditionally.
#[test]
fn an_ltr_relative_inline_uses_its_left_inset_when_both_sides_are_set() {
    let (plain, row_len) = render_rgba(&horizontal(""), 300, 150);
    let (shifted, shifted_row_len) = render_rgba(
        &horizontal("position: relative; left: 20px; right: 60px;"),
        300,
        150,
    );
    let (px, py, _, _) = red_bounds(&plain, row_len);
    let (sx, sy, _, _) = red_bounds(&shifted, shifted_row_len);
    assert_eq!(
        (sx as i64 - px as i64, sy as i64 - py as i64),
        (20, 0),
        "ltr keeps the left inset: plain ({px},{py}) shifted ({sx},{sy})"
    );
}

// `direction` only decides the inline axis: with both vertical insets set, a
// relative inline box keeps `top` even in an `rtl` containing block.
#[test]
fn a_relative_inline_keeps_top_when_both_vertical_insets_are_set() {
    let (plain, row_len) = render_rgba(&rtl(""), 300, 150);
    let (shifted, shifted_row_len) = render_rgba(
        &rtl("position: relative; top: 20px; bottom: 60px;"),
        300,
        150,
    );
    let (px, py, _, _) = red_bounds(&plain, row_len);
    let (sx, sy, _, _) = red_bounds(&shifted, shifted_row_len);
    assert_eq!(
        (sx as i64 - px as i64, sy as i64 - py as i64),
        (0, 20),
        "a vertical over-constraint keeps top in either direction: \
         plain ({px},{py}) shifted ({sx},{sy})"
    );
}

#[test]
fn a_relative_inline_moves_its_text() {
    let (plain, row_len) = render_rgba(&horizontal(""), 300, 150);
    let (shifted, shifted_row_len) = render_rgba(
        &horizontal("position: relative; left: 60px; top: 20px;"),
        300,
        150,
    );
    let (px, py, _, _) = red_bounds(&plain, row_len);
    let (sx, sy, _, _) = red_bounds(&shifted, shifted_row_len);
    assert_eq!(
        (sx as i64 - px as i64, sy as i64 - py as i64),
        (60, 20),
        "the relative insets move the span's glyphs: plain ({px},{py}) shifted ({sx},{sy})"
    );
}

#[test]
fn a_static_inline_ignores_its_insets() {
    // Negative control: insets only apply to a positioned box.
    let (plain, row_len) = render_rgba(&horizontal(""), 300, 150);
    let (static_insets, static_row_len) =
        render_rgba(&horizontal("left: 60px; top: 20px;"), 300, 150);
    assert_eq!(
        red_bounds(&plain, row_len),
        red_bounds(&static_insets, static_row_len),
        "insets on a static inline box must not move its text"
    );
}

#[test]
fn a_relative_inline_moves_its_text_along_the_writing_mode_axes() {
    // vertical-lr: the block axis runs +x and the inline axis +y, so a
    // block-start inset moves the glyphs right and an inline-start inset down.
    let (plain, row_len) = render_rgba(&vertical(""), 300, 220);
    let (shifted, shifted_row_len) = render_rgba(
        &vertical("position: relative; inset-block-start: 20px; inset-inline-start: 60px;"),
        300,
        220,
    );
    let (px, py, _, _) = red_bounds(&plain, row_len);
    let (sx, sy, _, _) = red_bounds(&shifted, shifted_row_len);
    assert_eq!(
        (sx as i64 - px as i64, sy as i64 - py as i64),
        (20, 60),
        "the insets are physical: plain ({px},{py}) shifted ({sx},{sy})"
    );
}
