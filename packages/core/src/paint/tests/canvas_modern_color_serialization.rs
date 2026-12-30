// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Canvas fillStyle/strokeStyle read-back for modern color syntaxes.

use crate::paint::canvas2d::serialize_css_color;

/// Values reported by Chrome headless (`ctx.fillStyle` / `ctx.strokeStyle`).
const CHROME_READ_BACK: [(&str, &str); 17] = [
    ("color(srgb 1 0 0)", "color(srgb 1 0 0)"),
    ("color(srgb 1 0 0 / 0.5)", "color(srgb 1 0 0 / 0.5)"),
    ("color(srgb 1 0 0 / none)", "color(srgb 1 0 0 / none)"),
    (
        "color(display-p3 0 1 0 / 0.25)",
        "color(display-p3 0 1 0 / 0.25)",
    ),
    ("color(xyz 0.5 0.5 0.5)", "color(xyz-d65 0.5 0.5 0.5)"),
    ("lab(50% 40 59.5)", "lab(50 40 59.5)"),
    ("lab(50 40 59.5 / 0.5)", "lab(50 40 59.5 / 0.5)"),
    ("lch(50% 40 30)", "lch(50 40 30)"),
    ("lch(50 40 30 / none)", "lch(50 40 30 / none)"),
    ("oklab(50% 0.1 0.1 / 0.5)", "oklab(0.5 0.1 0.1 / 0.5)"),
    ("oklch(0.5 0.1 200 / 0.5)", "oklch(0.5 0.1 200 / 0.5)"),
    ("oklch(0.5 none none)", "oklch(0.5 none none)"),
    ("color-mix(in srgb, red 50%, blue)", "color(srgb 0.5 0 0.5)"),
    ("hsl(120 50% 50% / 0.5)", "rgba(64, 191, 64, 0.5)"),
    ("hsl(120 50% 50% / none)", "hsl(120 50% 50% / none)"),
    ("hsl(none 50% 50%)", "#bf4040"),
    ("rgb(none 0 0)", "#000000"),
];

#[test]
fn modern_canvas_colors_read_back_as_chrome_does() {
    for (input, expected) in CHROME_READ_BACK {
        assert_eq!(
            serialize_css_color(input).as_deref(),
            Some(expected),
            "{input}"
        );
    }
}

/// Sand mixes oklab through XYZ, so its components differ in the fifth digit
/// from Chrome's `oklab(0.539974 0.0962086 -0.0928316)`.
#[test]
fn oklab_color_mix_reads_back_near_chrome() {
    let got = serialize_css_color("color-mix(in oklab, red, blue)").expect("mix");
    let body = got
        .strip_prefix("oklab(")
        .and_then(|b| b.strip_suffix(')'))
        .expect("oklab()");
    let parts: Vec<&str> = body.split(' ').collect();
    assert_eq!(parts.len(), 3, "{got}");
    for (got, chrome) in parts.iter().zip([0.539974f32, 0.0962086, -0.0928316]) {
        let value: f32 = got.parse().expect("number");
        assert!((value - chrome).abs() < 1e-4, "{got} vs {chrome}");
    }
}
