// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pixel checks for SVG reference filters, effect order, and SVG sizing.

#![cfg(test)]

use crate::DomHandle;

fn render(html: &str, width: u32, height: u32) -> Vec<u8> {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(width, height);
    dom.resolve_layout();
    dom.resolve_layout();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (width * height * 4) as usize..].to_vec()
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 3] {
    let offset = ((y * width + x) * 4) as usize;
    [pixels[offset], pixels[offset + 1], pixels[offset + 2]]
}

fn within(got: [u8; 3], want: [u8; 3]) -> bool {
    got.iter()
        .zip(want)
        .all(|(a, b)| (i32::from(*a) - i32::from(b)).abs() <= 3)
}

#[track_caller]
fn assert_color(pixels: &[u8], width: u32, x: u32, y: u32, want: [u8; 3], what: &str) {
    let got = pixel(pixels, width, x, y);
    assert!(
        within(got, want),
        "{what}: at ({x},{y}) got {got:?}, want {want:?}"
    );
}

/// The `[x0, y0, x1, y1]` bounds of pixels matching `color`.
fn color_bounds(pixels: &[u8], width: u32, height: u32, color: [u8; 3]) -> Option<[u32; 4]> {
    let mut bounds: Option<[u32; 4]> = None;
    for y in 0..height {
        for x in 0..width {
            if !within(pixel(pixels, width, x, y), color) {
                continue;
            }
            let entry = bounds.get_or_insert([x, y, x + 1, y + 1]);
            entry[0] = entry[0].min(x);
            entry[1] = entry[1].min(y);
            entry[2] = entry[2].max(x + 1);
            entry[3] = entry[3].max(y + 1);
        }
    }
    bounds
}

#[test]
fn reference_color_matrix_and_component_transfer_filters_paint() {
    let html = r##"<!DOCTYPE html><style>
      html,body{margin:0}
      div{position:absolute;width:100px;height:100px;top:100px}
      .a{left:60px;background:fuchsia}
      .b{left:60px;backdrop-filter:url(#invert)}
      .a2{left:180px;background:fuchsia}
      .b2{left:180px;backdrop-filter:url(#invert2)}
      .plain{left:300px;background:fuchsia}
      .filtered{left:60px;top:260px;background:fuchsia;filter:url(#invert)}
      .missing{left:180px;top:260px;background:fuchsia;backdrop-filter:url(#nope)}
    </style>
    <svg>
      <filter id="invert" color-interpolation-filters="sRGB">
        <feComponentTransfer>
          <feFuncR type="table" tableValues="1 0"/>
          <feFuncG type="table" tableValues="1 0"/>
          <feFuncB type="table" tableValues="1 0"/>
        </feComponentTransfer>
      </filter>
      <filter id="invert2" color-interpolation-filters="sRGB">
        <feColorMatrix type="matrix"
          values="-1 0 0 0 1 0 -1 0 0 1 0 0 -1 0 1 0 0 0 1 0"/>
      </filter>
    </svg>
    <div class="a"></div><div class="b"></div>
    <div class="a2"></div><div class="b2"></div>
    <div class="plain"></div>
    <div class="filtered"></div><div class="missing"></div>"##;
    let pixels = render(html, 800, 600);
    assert_color(
        &pixels,
        800,
        110,
        150,
        [0, 255, 0],
        "component transfer backdrop",
    );
    assert_color(&pixels, 800, 230, 150, [0, 255, 0], "color matrix backdrop");
    assert_color(&pixels, 800, 350, 150, [255, 0, 255], "unfiltered fuchsia");
    assert_color(&pixels, 800, 110, 310, [0, 255, 0], "filter url");
    assert_color(&pixels, 800, 230, 310, [255, 0, 255], "missing filter id");
}

#[test]
fn inline_svg_without_viewbox_draws_at_css_size() {
    let square = r##"<!DOCTYPE html><style>
      html,body{margin:0}
      svg{display:block;width:100px;height:100px;background:lightgray;
          overflow:visible}
    </style><svg><rect width="100" height="100" fill="green"/></svg>"##;
    let pixels = render(square, 120, 120);
    assert_eq!(
        color_bounds(&pixels, 120, 120, [0, 128, 0]),
        Some([0, 0, 100, 100]),
        "100x100 CSS box"
    );

    let clipped = r##"<!DOCTYPE html><style>
      html,body{margin:0}
      svg{display:block;width:200px;height:50px;overflow:hidden}
    </style><svg><rect width="100" height="100" fill="green"/></svg>"##;
    let pixels = render(clipped, 220, 120);
    assert_eq!(
        color_bounds(&pixels, 220, 120, [0, 128, 0]),
        Some([0, 0, 100, 50]),
        "200x50 clipped CSS box"
    );

    let visible = r##"<!DOCTYPE html><style>
      html,body{margin:0}
      svg{display:block;width:200px;height:50px;overflow:visible}
    </style><svg><rect width="100" height="100" fill="green"/></svg>"##;
    let pixels = render(visible, 220, 120);
    assert_eq!(
        color_bounds(&pixels, 220, 120, [0, 128, 0]),
        Some([0, 0, 100, 100]),
        "200x50 visible overflow CSS box"
    );
}

fn image_page(attrs: &str) -> String {
    let src = format!(
        "data:image/svg+xml,<svg xmlns=\"http://www.w3.org/2000/svg\" {attrs}>\
         <rect fill=\"blue\" x=\"2\" y=\"2\" height=\"6\" width=\"6\"/></svg>"
    );
    format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}\
         img{{display:block;width:20px;height:30px}}</style>\
         <img src='{src}'>"
    )
}

#[test]
fn svg_image_synthesizes_viewbox_and_honors_preserve_aspect() {
    let cases: [(&str, [u32; 4]); 12] = [
        ("width=\"10\" height=\"10\"", [4, 6, 16, 24]),
        ("", [2, 2, 8, 8]),
        ("width=\"10\"", [4, 2, 16, 8]),
        ("height=\"10\"", [2, 6, 8, 24]),
        ("width=\"0\" height=\"10\"", [2, 2, 8, 8]),
        ("width=\"10\" height=\"0\"", [2, 2, 8, 8]),
        ("width=\"100%25\" height=\"100%25\"", [2, 2, 8, 8]),
        ("width=\"10\" height=\"10%25\"", [4, 20, 16, 30]),
        ("viewBox=\"0 0 10 10\"", [4, 9, 16, 21]),
        (
            "viewBox=\"0 0 10 10\" preserveAspectRatio=\"none\"",
            [4, 6, 16, 24],
        ),
        (
            "viewBox=\"0 0 10 10\" preserveAspectRatio=\"xMinYMin meet\"",
            [4, 4, 16, 16],
        ),
        (
            "viewBox=\"0 0 10 10\" preserveAspectRatio=\"xMaxYMax slice\"",
            [0, 6, 14, 24],
        ),
    ];
    for (attrs, want) in cases {
        let pixels = render(&image_page(attrs), 40, 40);
        let got = color_bounds(&pixels, 40, 40, [0, 0, 255]);
        assert_eq!(got, Some(want), "{attrs}");
    }
}

#[test]
fn an_svg_data_url_that_starts_with_a_comment_paints() {
    let html = r##"<!DOCTYPE html><style>html,body{margin:0}
      div{width:40px;height:40px;background-image:url("data:image/svg+xml,%3C!-- size --%3E%3Csvg xmlns='http://www.w3.org/2000/svg'%3E%3Crect width='100%25' height='100%25' fill='%23008000'/%3E%3C/svg%3E")}
    </style><div></div>"##;
    let pixels = render(html, 80, 80);
    assert_color(&pixels, 80, 20, 20, [0, 128, 0], "inside the box");
    assert_color(&pixels, 80, 60, 20, [255, 255, 255], "beside the box");
}
