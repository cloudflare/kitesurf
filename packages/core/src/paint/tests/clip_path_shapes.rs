// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// `clip-path: circle(50%)` resolves percentages against `sqrt(w^2 + h^2) / sqrt(2)`,
// and `ellipse(closest-side closest-side)` resolves each semi-axis along its own axis.
// https://drafts.csswg.org/css-shapes-1/#funcdef-basic-shape-circle
// https://drafts.csswg.org/css-shapes-1/#funcdef-basic-shape-ellipse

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
    (pixels, info.line_size)
}

fn pixel_is_red(pixels: &[u8], line_size: usize, x: usize, y: usize) -> bool {
    let idx = y * line_size + x * 4;
    pixels[idx] > 240 && pixels[idx + 1] < 16 && pixels[idx + 2] < 16
}

fn pixel_is_white(pixels: &[u8], line_size: usize, x: usize, y: usize) -> bool {
    let idx = y * line_size + x * 4;
    pixels[idx] > 240 && pixels[idx + 1] > 240 && pixels[idx + 2] > 240
}

const EVENODD_POLYGON: &str = "polygon(evenodd, 0 0, 100px 0, 100px 100px, 0 100px, 0 0, \
    25px 25px, 75px 25px, 75px 75px, 25px 75px, 25px 25px)";
const NONZERO_POLYGON: &str = "polygon(0 0, 100px 0, 100px 100px, 0 100px, 0 0, \
    25px 25px, 75px 25px, 75px 75px, 25px 75px, 25px 25px)";

#[test]
fn a_polygon_far_larger_than_its_box_still_clips() {
    let html = "<!doctype html><style>body{margin:0;background:white}div{width:100px;height:100px;\
        background:red;clip-path:polygon(0 0,2000000px 0,2000000px 2000000px)}</style><div></div>";
    let (pixels, line_size) = render_rgba(html, 100, 100);
    assert!(pixel_is_red(&pixels, line_size, 80, 20));
    assert!(pixel_is_white(&pixels, line_size, 20, 80));
}

#[test]
fn circle_percentage_radius_uses_normalized_diagonal() {
    // 200x100 box -> normalized diagonal = sqrt(200^2 + 100^2) / sqrt(2) ~= 158.11px.
    // circle(50%) => r ~= 79.06px about (100, 50):
    // - (170, 50) is dx=70 < 79.06 -> inside (red)
    // - (188, 50) is dx=88 > 79.06 -> outside (white; width-based r=100 would wrongly keep it red)
    let html = r##"<!doctype html><html><head><style>
      html, body { margin: 0; background: white; }
      #box { width: 200px; height: 100px; background: rgb(255, 0, 0); clip-path: circle(50%); }
    </style></head><body><div id="box"></div></body></html>"##;
    let (pixels, line_size) = render_rgba(html, 200, 100);
    assert!(
        pixel_is_red(&pixels, line_size, 170, 50),
        "(170, 50) must be inside circle(50%)"
    );
    assert!(
        !pixel_is_red(&pixels, line_size, 188, 50),
        "(188, 50) must be outside circle(50%) (r ~= 79.06, not 100)"
    );
}

#[test]
fn ellipse_closest_side_resolves_each_axis_independently() {
    // 200x100 box -> ellipse(closest-side closest-side) has rx=100, ry=50 about (100, 50):
    // - (180, 50) is dx=80 < 100 -> inside (red; using min(w,h)/2 = 50 would wrongly clip it)
    let html = r##"<!doctype html><html><head><style>
      html, body { margin: 0; background: white; }
      #box { width: 200px; height: 100px; background: rgb(255, 0, 0); clip-path: ellipse(closest-side closest-side); }
    </style></head><body><div id="box"></div></body></html>"##;
    let (pixels, line_size) = render_rgba(html, 200, 100);
    assert!(
        pixel_is_red(&pixels, line_size, 180, 50),
        "(180, 50) must be inside ellipse(closest-side closest-side) with rx=100"
    );
}

#[test]
fn path_and_shape_relative_outlines_clip_identically() {
    // One outline with a relative smooth curve and an arc, written as `path()` and `shape()`.
    let clips = [
        r##"path("M 20 20 l 120 0 c 30 0 30 40 0 40 s -30 40 -120 40 a 40 40 0 0 0 0 -40 z")"##,
        "shape(from 20px 20px, line by 120px 0px, curve by 0px 40px with 30px 0px / 30px 40px, smooth by -120px 40px with -30px 40px, arc by 0px -40px of 40px 40px ccw small, close)",
    ];
    let mut renders = Vec::new();
    let mut line_size = 0;
    for clip in clips {
        let html = format!(
            r##"<!doctype html><html><head><style>
      html, body {{ margin: 0; background: white; }}
      #box {{ width: 160px; height: 160px; background: rgb(255, 0, 0); clip-path: {clip}; }}
    </style></head><body><div id="box"></div></body></html>"##
        );
        let (pixels, size) = render_rgba(&html, 160, 160);
        renders.push(pixels);
        line_size = size;
    }
    assert!(
        !pixel_is_red(&renders[0], line_size, 2, 2),
        "the outline must clip the box corner"
    );
    let differing = renders[0]
        .iter()
        .zip(&renders[1])
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        differing, 0,
        "path() and shape() must clip to the same pixels"
    );
}

#[test]
fn shape_percentage_coordinate_resolves_against_box() {
    // 200x100 box: the outline covers 0%..50% horizontally, so only the left half is red.
    let html = r##"<!doctype html><html><head><style>
      html, body { margin: 0; background: white; }
      #box { width: 200px; height: 100px; background: rgb(255, 0, 0);
        clip-path: shape(from 0% 0%, line to 50% 0%, line to 50% 100%, line to 0% 100%, close); }
    </style></head><body><div id="box"></div></body></html>"##;
    let (pixels, line_size) = render_rgba(html, 200, 100);
    assert!(
        pixel_is_red(&pixels, line_size, 50, 50),
        "(50, 50) must be inside the clipped left half"
    );
    assert!(
        !pixel_is_red(&pixels, line_size, 150, 50),
        "(150, 50) must be outside the clipped left half"
    );
}

#[test]
fn evenodd_polygon_clip_punches_a_hole() {
    // Both contours wind the same way, so only even-odd clears the 25..75 inner square.
    let render = |clip: &str| {
        let html = format!(
            r##"<!doctype html><html><head><style>
      html, body {{ margin: 0; background: white; }}
      #box {{ width: 100px; height: 100px; background: rgb(255, 0, 0); clip-path: {clip}; }}
    </style></head><body><div id="box"></div></body></html>"##
        );
        render_rgba(&html, 100, 100)
    };
    let (evenodd, line_size) = render(EVENODD_POLYGON);
    assert!(
        pixel_is_red(&evenodd, line_size, 10, 10),
        "(10, 10) must be inside the outer contour"
    );
    assert!(
        pixel_is_white(&evenodd, line_size, 50, 50),
        "(50, 50) must show the page background inside the even-odd hole"
    );
    let (nonzero, line_size) = render(NONZERO_POLYGON);
    assert!(
        pixel_is_red(&nonzero, line_size, 50, 50),
        "(50, 50) must be red without evenodd"
    );
}

#[test]
fn evenodd_polygon_clip_with_opacity_keeps_the_hole() {
    // opacity:0.5 records a push_layer with the same even-odd clip.
    let html = format!(
        r##"<!doctype html><html><head><style>
      html, body {{ margin: 0; background: white; }}
      #box {{ width: 100px; height: 100px; background: rgb(255, 0, 0);
        opacity: 0.5; clip-path: {EVENODD_POLYGON}; }}
    </style></head><body><div id="box"></div></body></html>"##
    );
    let (pixels, line_size) = render_rgba(&html, 100, 100);
    let inside = 10 * line_size + 10 * 4;
    assert!(
        pixels[inside] > 240 && (80..=180).contains(&pixels[inside + 1]),
        "(10, 10) must be half-opacity red"
    );
    assert!(
        pixel_is_white(&pixels, line_size, 50, 50),
        "(50, 50) must show the page background inside the even-odd hole"
    );
}
