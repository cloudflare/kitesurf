// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Painted-pixel checks for `backdrop-filter` Backdrop Roots and `clip-path`
//! geometry boxes.
//! https://drafts.fxtf.org/filter-effects-2/#BackdropRoot
//! https://drafts.csswg.org/css-shapes-1/#typedef-geometry-box

#![cfg(test)]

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

fn pixel(pixels: &[u8], stride: usize, x: u32, y: u32) -> [u8; 4] {
    let offset = y as usize * stride + x as usize * 4;
    [
        pixels[offset],
        pixels[offset + 1],
        pixels[offset + 2],
        pixels[offset + 3],
    ]
}

fn is_white(px: [u8; 4]) -> bool {
    px[0] >= 235 && px[1] >= 235 && px[2] >= 235
}

fn is_cyan(px: [u8; 4]) -> bool {
    px[0] < 40 && px[1] > 215 && px[2] > 215
}

fn is_red(px: [u8; 4]) -> bool {
    px[0] > 215 && px[1] < 40 && px[2] < 40
}

fn is_blue(px: [u8; 4]) -> bool {
    px[0] < 40 && px[1] < 40 && px[2] > 215
}

/// A white page with a green block whose bottom edge is the top edge of a
/// 100x100 `backdrop-filter: blur(10px)` box. The backdrop inside the box is
/// white, so a filter input that reaches past the border box samples the
/// neighbour and tints the top of the box green.
fn blur_over_neighbour_page() -> &'static str {
    r#"<!doctype html><html><head><style>
      html, body { margin: 0; background: #fff; }
      .neighbour {
        position: absolute; left: 0; top: 0;
        width: 200px; height: 100px;
        background: #008000;
      }
      .box {
        position: absolute; left: 0; top: 100px;
        width: 100px; height: 100px;
        box-sizing: border-box;
        border: 1px solid #0000ff;
        backdrop-filter: blur(10px);
      }
    </style></head><body>
      <div class="neighbour"></div>
      <div class="box"></div>
    </body></html>"#
}

#[test]
fn backdrop_filter_blur_does_not_sample_outside_the_border_box() {
    let (pixels, stride) = render_rgba(blur_over_neighbour_page(), 200, 200);

    // 6px inside the border box's top edge, clear of the 1px blue border.
    for y in 106..114 {
        for x in 15..85 {
            let px = pixel(&pixels, stride, x, y);
            assert!(
                is_white(px),
                "green from above the border box bled into the backdrop-filter at ({x}, {y}): {px:?}"
            );
        }
    }

    // The page is opaque, so the filtered backdrop must be composited with full
    // alpha everywhere inside the box.
    for y in 102..198 {
        for x in 2..98 {
            let px = pixel(&pixels, stride, x, y);
            assert_eq!(px[3], 255, "transparent fringe at ({x}, {y}): {px:?}");
        }
    }
}

/// A cyan backdrop with a green 50x50 Backdrop Root whose child is a probe at
/// (100, 20) holding `backdrop-filter: invert(1)`. The probe sits outside the
/// root's green paint, so it inverts the cyan backdrop: red when the root does
/// not isolate, cyan when it does.
fn backdrop_root_page(root_style: &str) -> String {
    format!(
        r#"<!doctype html><html><head><style>
          html, body {{ margin: 0; background: #fff; }}
          .backdrop {{
            position: absolute; left: 0; top: 0;
            width: 200px; height: 200px;
            background: #00ffff;
          }}
          .root {{
            position: absolute; left: 0; top: 0;
            width: 50px; height: 50px;
            background: #008000;
            {root_style}
          }}
          .probe {{
            position: absolute; left: 100px; top: 20px;
            width: 40px; height: 40px;
            backdrop-filter: invert(1);
          }}
        </style></head><body>
          <div class="backdrop"></div>
          <div class="root"><div class="probe"></div></div>
        </body></html>"#
    )
}

fn probe_pixel(root_style: &str) -> [u8; 4] {
    let (pixels, stride) = render_rgba(&backdrop_root_page(root_style), 200, 200);
    pixel(&pixels, stride, 120, 40)
}

/// Negative control: without a Backdrop Root the probe inverts the cyan
/// backdrop painted behind its ancestor, so every root that isolates must
/// differ from this.
#[test]
fn nested_backdrop_filter_filters_the_backdrop_without_a_root() {
    let px = probe_pixel("");
    assert!(
        is_red(px),
        "expected the probe to invert the cyan backdrop to red, got {px:?}"
    );
}

#[test]
fn backdrop_root_isolates_a_nested_backdrop_filter() {
    for root_style in [
        "mix-blend-mode: darken;",
        "backdrop-filter: invert(0.5);",
        "isolation: isolate;",
        "will-change: backdrop-filter;",
        "will-change: mix-blend-mode;",
        "will-change: clip-path;",
    ] {
        let px = probe_pixel(root_style);
        assert!(
            is_cyan(px),
            "`{root_style}` did not isolate the nested backdrop-filter from the \
             backdrop behind the root, got {px:?}"
        );
    }
}

/// `clip-path: inset(0)` clips nothing away but still makes the element a
/// Backdrop Root, which the renderer has to honour for the element's own
/// clip layer.
#[test]
fn clip_path_isolates_a_nested_backdrop_filter() {
    let px = probe_pixel("clip-path: inset(0);");
    assert!(
        is_cyan(px),
        "`clip-path` did not isolate the nested backdrop-filter from the backdrop \
         behind the root, got {px:?}"
    );
}

/// A 100x100 border-box at (20, 20) with a 10px blue border and 10px padding:
/// its border box is 20..120, padding box 30..110 and content box 40..100.
fn clip_path_page(clip_path: &str) -> String {
    format!(
        r#"<!doctype html><html><head><style>
          html, body {{ margin: 0; background: #fff; }}
          .box {{
            position: absolute; left: 20px; top: 20px;
            width: 100px; height: 100px;
            box-sizing: border-box;
            border: 10px solid #0000ff;
            padding: 10px;
            background: #ff0000;
            clip-path: {clip_path};
          }}
        </style></head><body><div class="box"></div></body></html>"#
    )
}

#[test]
fn clip_path_geometry_boxes_clip_at_their_own_box() {
    // `padding-box` drops the border ring but keeps the padding ring.
    let (pixels, stride) = render_rgba(&clip_path_page("padding-box"), 200, 200);
    assert!(
        is_white(pixel(&pixels, stride, 25, 70)),
        "padding-box kept the border ring: {:?}",
        pixel(&pixels, stride, 25, 70)
    );
    assert!(
        is_red(pixel(&pixels, stride, 70, 70)),
        "padding-box clipped away the padding ring: {:?}",
        pixel(&pixels, stride, 70, 70)
    );

    // `content-box` also drops the padding ring.
    let (pixels, stride) = render_rgba(&clip_path_page("content-box"), 200, 200);
    assert!(
        is_white(pixel(&pixels, stride, 35, 70)),
        "content-box kept the padding ring: {:?}",
        pixel(&pixels, stride, 35, 70)
    );
    assert!(
        is_red(pixel(&pixels, stride, 70, 70)),
        "content-box clipped away the content box: {:?}",
        pixel(&pixels, stride, 70, 70)
    );

    // Negative control: `border-box` clips nothing away, so the border paints.
    let (pixels, stride) = render_rgba(&clip_path_page("border-box"), 200, 200);
    assert!(
        is_blue(pixel(&pixels, stride, 25, 70)),
        "border-box dropped the border ring: {:?}",
        pixel(&pixels, stride, 25, 70)
    );
    assert!(
        is_red(pixel(&pixels, stride, 70, 70)),
        "border-box dropped the content box: {:?}",
        pixel(&pixels, stride, 70, 70)
    );
}
