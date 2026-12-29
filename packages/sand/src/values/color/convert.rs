// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Color space conversions, ported from Stylo color/convert.rs.
use super::{Color, ColorSpace, ALPHA_NONE};
pub(crate) fn normalize(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v
    }
}
pub(crate) fn normalize_hue(h: f32) -> f32 {
    if !h.is_finite() {
        return 0.0;
    }
    h - 360.0 * (h / 360.0).floor()
}
fn pick(cond: bool, a: f32, b: f32) -> f32 {
    if cond {
        a
    } else {
        b
    }
}
#[inline(never)]
fn rgb_to_hue_min_max(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let r_hue = (g - b) / d + if g < b { 6.0 } else { 0.0 };
    let hue = if d == 0.0 {
        f32::NAN
    } else if max == r {
        60.0 * r_hue
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (hue, min, max)
}
#[inline(never)]
fn hsl_to_rgb(from: &[f32; 3]) -> [f32; 3] {
    fn h2r(t1: f32, t2: f32, hue: f32) -> f32 {
        let hue = normalize_hue(hue);
        let first = pick(hue * 6.0 < 360.0, t1 + (t2 - t1) * hue / 60.0, t2);
        let second = pick(hue * 3.0 < 720.0, t1 + (t2 - t1) * (240.0 - hue) / 60.0, t1);
        pick(hue * 2.0 < 360.0, first, second)
    }
    let hue = normalize_hue(normalize(from[0]));
    let s = normalize(from[1]) / 100.0;
    let l = normalize(from[2]) / 100.0;
    let t2 = pick(l <= 0.5, l * (s + 1.0), l + s - l * s);
    let t1 = l * 2.0 - t2;
    [hue + 120.0, hue, hue - 120.0].map(|h| h2r(t1, t2, h))
}
#[inline(never)]
fn rgb_to_hsl(from: &[f32; 3]) -> [f32; 3] {
    let (hue, min, max) = rgb_to_hue_min_max(from[0], from[1], from[2]);
    let (l, d) = ((min + max) / 2.0, max - min);
    let zero = d == 0.0 || l == 0.0 || l == 1.0;
    let s = pick(zero, 0.0, (max - l) / l.min(1.0 - l));
    [hue, s * 100.0, l * 100.0]
}
#[inline(never)]
fn hwb_to_rgb(from: &[f32; 3]) -> [f32; 3] {
    let hue = normalize(from[0]);
    let w = normalize(from[1]) / 100.0;
    let b = normalize(from[2]) / 100.0;
    let gray = w / (w + b);
    let x = 1.0 - w - b;
    let rgb = hsl_to_rgb(&[hue, 100.0, 50.0]).map(|v| v * x + w);
    if w + b >= 1.0 {
        [gray, gray, gray]
    } else {
        rgb
    }
}
#[inline(never)]
fn rgb_to_hwb(from: &[f32; 3]) -> [f32; 3] {
    let (hue, min, max) = rgb_to_hue_min_max(from[0], from[1], from[2]);
    [hue, min * 100.0, (1.0 - max) * 100.0]
}

pub(crate) fn convert(color: Color, space: ColorSpace) -> Color {
    if color.space == space {
        return color;
    }
    let comps = [color.c0(), color.c1(), color.c2()].map(|v| normalize(v.unwrap_or(0.0)));
    let result = match (color.space, space) {
        (ColorSpace::Srgb, ColorSpace::Hsl) => rgb_to_hsl(&comps),
        (ColorSpace::Srgb, ColorSpace::Hwb) => rgb_to_hwb(&comps),
        (ColorSpace::Hsl, ColorSpace::Srgb) => hsl_to_rgb(&comps),
        (ColorSpace::Hwb, ColorSpace::Srgb) => hwb_to_rgb(&comps),
        (ColorSpace::Hsl, ColorSpace::Hwb) => rgb_to_hwb(&hsl_to_rgb(&comps)),
        (ColorSpace::Hwb, ColorSpace::Hsl) => rgb_to_hsl(&hwb_to_rgb(&comps)),
        _ => comps,
    };
    let opt = |v: f32| (!v.is_nan()).then_some(v);
    let alpha = (color.flags & ALPHA_NONE == 0).then_some(color.alpha);
    Color::from_options(space, result.map(opt), alpha)
}
