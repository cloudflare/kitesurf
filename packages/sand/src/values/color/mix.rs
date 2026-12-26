// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Color mixing, ported from Stylo color/mix.rs.
use super::{Color, ColorSpace, ALPHA_NONE, C0_NONE, C1_NONE, C2_NONE, IS_LEGACY_SRGB};
pub(crate) const NORMALIZE_WEIGHTS: u8 = 1;
pub(crate) const RESULT_MODERN: u8 = 2;
const HUE_NAMES: &str = "shorter longer increasing decreasing specified";
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HueMethod {
    Shorter,
    Longer,
    Increasing,
    Decreasing,
    Specified,
}
impl HueMethod {
    pub(crate) fn name(self) -> &'static str {
        HUE_NAMES
            .split_ascii_whitespace()
            .nth(self as usize)
            .unwrap_or("")
    }
    pub(crate) fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "shorter" => Self::Shorter,
            "longer" => Self::Longer,
            "increasing" => Self::Increasing,
            "decreasing" => Self::Decreasing,
            "specified" => Self::Specified,
            _ => return None,
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Interpolation {
    pub space: ColorSpace,
    pub hue: HueMethod,
}
impl Interpolation {
    pub(crate) fn default_oklab() -> Self {
        Self {
            space: ColorSpace::Oklab,
            hue: HueMethod::Shorter,
        }
    }
    pub(crate) fn is_default(&self) -> bool {
        self.space == ColorSpace::Oklab
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Mix,
    Left,
    Right,
    None,
}
impl Outcome {
    fn from(l: &Color, r: &Color, flag: u8) -> Self {
        match (l.flags & flag != 0, r.flags & flag != 0) {
            (true, true) => Self::None,
            (true, false) => Self::Right,
            (false, true) => Self::Left,
            (false, false) => Self::Mix,
        }
    }
}
fn raw(c: &Color) -> [f32; 4] {
    [c.components[0], c.components[1], c.components[2], c.alpha]
}
fn carry_forward(target: &mut Color, source: &Color) {
    use ColorSpace as S;
    let (ss, ts) = (source.space, target.space);
    if ss == ts || (ss.is_rgb_or_xyz_like() && ts.is_rgb_or_xyz_like()) {
        return;
    }
    let f = source.flags;
    let lab = |s: S| matches!(s, S::Lab | S::Lch | S::Oklab | S::Oklch);
    let lch = |s: S| matches!(s, S::Lch | S::Oklch);
    let hue = |s: S| matches!(s, S::Hsl | S::Hwb);
    let mut add = 0u8;
    if lab(ss) && lab(ts) {
        add |= f & C0_NONE;
    }
    if lab(ss) && ts == S::Hsl && f & C0_NONE != 0 {
        add |= C2_NONE;
    }
    if ss == S::Hsl && lab(ts) && f & C2_NONE != 0 {
        add |= C0_NONE;
    }
    if matches!(ss, S::Hsl | S::Lch | S::Oklch) && matches!(ts, S::Hsl | S::Lch | S::Oklch) {
        add |= f & C1_NONE;
    }
    if hue(ss) && hue(ts) {
        add |= f & C0_NONE;
    }
    if hue(ss) && lch(ts) && f & C0_NONE != 0 {
        add |= C2_NONE;
    }
    if lch(ss) && hue(ts) && f & C2_NONE != 0 {
        add |= C0_NONE;
    }
    if lch(ss) && lch(ts) {
        add |= f & C2_NONE;
    }
    if matches!(ss, S::Lab | S::Oklab) && matches!(ts, S::Lab | S::Oklab) {
        add |= f & (C1_NONE | C2_NONE);
    }
    target.flags |= add;
}
fn normalize_hue(v: f32) -> f32 {
    v - 360.0 * (v / 360.0).floor()
}
fn adjust_hue(l: &mut f32, r: &mut f32, method: HueMethod) {
    if l.is_nan() {
        *l = if r.is_nan() { 0.0 } else { *r };
    }
    if r.is_nan() {
        *r = *l;
    }
    if method == HueMethod::Specified {
        return;
    }
    *l = normalize_hue(*l);
    *r = normalize_hue(*r);
    let d = *r - *l;
    match method {
        HueMethod::Shorter => *l += if d > 180.0 { 360.0 } else { 0.0 },
        HueMethod::Longer => {
            *l += if 0.0 < d && d < 180.0 { 360.0 } else { 0.0 };
            *r += if -180.0 < d && d <= 0.0 { 360.0 } else { 0.0 };
        }
        HueMethod::Increasing => *r += if *r < *l { 360.0 } else { 0.0 },
        HueMethod::Decreasing => *l += if *l < *r { 360.0 } else { 0.0 },
        HueMethod::Specified => {}
    }
    if method == HueMethod::Shorter && d < -180.0 {
        *r += 360.0;
    }
}
fn mix_with_weights(left: &Color, lw: f32, right: &Color, rw: f32, method: HueMethod) -> Color {
    let space = left.space;
    let outcomes = [
        Outcome::from(left, right, C0_NONE),
        Outcome::from(left, right, C1_NONE),
        Outcome::from(left, right, C2_NONE),
        Outcome::from(left, right, ALPHA_NONE),
    ];
    let (l, r) = (raw(left), raw(right));
    let (interp, la, ra, alpha_none) = match outcomes[3] {
        Outcome::Mix => (l[3] * lw + r[3] * rw, l[3], r[3], false),
        Outcome::Left => (l[3], l[3], l[3], false),
        Outcome::Right => (r[3], r[3], r[3], false),
        Outcome::None => (0.0, 1.0, 1.0, true),
    };
    let (interp, la, ra) = (
        interp.clamp(0.0, 1.0),
        la.clamp(0.0, 1.0),
        ra.clamp(0.0, 1.0),
    );
    let (mut flags, mut result) = (if alpha_none { ALPHA_NONE } else { 0 }, [0.0f32; 4]);
    let hue_index = space.hue_index();
    for i in 0..3 {
        result[i] = match outcomes[i] {
            Outcome::Mix if hue_index == Some(i) => {
                let (mut a, mut b) = (l[i], r[i]);
                adjust_hue(&mut a, &mut b, method);
                normalize_hue(a * lw + b * rw)
            }
            Outcome::Mix => {
                let v = l[i] * lw * la + r[i] * rw * ra;
                if interp == 0.0 {
                    v
                } else {
                    v / interp
                }
            }
            Outcome::Left | Outcome::Right => {
                let used = if outcomes[i] == Outcome::Left {
                    l[i]
                } else {
                    r[i]
                };
                if method == HueMethod::Longer && hue_index == Some(i) {
                    let (mut a, mut b) = (used, used);
                    adjust_hue(&mut a, &mut b, method);
                    normalize_hue(a * lw + b * rw)
                } else {
                    used
                }
            }
            Outcome::None => {
                flags |= match i {
                    0 => C0_NONE,
                    1 => C1_NONE,
                    _ => C2_NONE,
                };
                0.0
            }
        };
    }
    result[3] = interp;
    let mut out = Color::from_options(
        space,
        [Some(result[0]), Some(result[1]), Some(result[2])],
        Some(result[3]),
    );
    out.flags = flags;
    out
}
fn convert_for_mix(color: &Color, space: ColorSpace) -> Color {
    let mut converted = color.convert(space);
    carry_forward(&mut converted, color);
    converted
}
pub(crate) fn mix_many(interp: Interpolation, items: &[(Color, f32)], flags: u8) -> Color {
    let all_legacy = items.iter().all(|(c, _)| c.is_legacy_syntax());
    let finalize = |mut result: Color| -> Color {
        let modern = flags & RESULT_MODERN != 0;
        if modern && result.is_legacy_syntax() && !result.has_none() {
            let mut srgb = result.convert(ColorSpace::Srgb);
            srgb.flags &= !IS_LEGACY_SRGB;
            result = srgb;
        }
        if !modern && all_legacy {
            result = result.into_srgb_legacy();
        }
        result
    };
    if items.is_empty() {
        return finalize(Color::TRANSPARENT_BLACK.convert(interp.space));
    }
    let normalize = flags & NORMALIZE_WEIGHTS != 0;
    let (mut weight_scale, mut alpha_multiplier, mut zero_sum) = (1.0, 1.0, false);
    if normalize {
        let sum: f32 = items.iter().map(|(_, w)| *w).sum();
        if sum == 0.0 {
            zero_sum = true;
            alpha_multiplier = 0.0;
        } else if (sum - 1.0).abs() > f32::EPSILON {
            weight_scale = 1.0 / sum;
            if sum < 1.0 {
                alpha_multiplier = sum;
            }
        }
    }
    let (first, rest) = items.split_first().unwrap();
    let mut acc_color = convert_for_mix(&first.0, interp.space);
    let mut acc_weight = first.1 * weight_scale;
    for (color, weight) in rest {
        let weight = *weight * weight_scale;
        let combined = acc_weight + weight;
        if combined == 0.0 && !zero_sum {
            continue;
        }
        let right = convert_for_mix(color, interp.space);
        let (lw, rw) = if zero_sum {
            (0.5, 0.5)
        } else if normalize {
            (acc_weight / combined, weight / combined)
        } else {
            (acc_weight, weight)
        };
        acc_color = mix_with_weights(&acc_color, lw, &right, rw, interp.hue);
        acc_weight = combined;
    }
    let comps = raw(&acc_color);
    let alpha = ((comps[3] * alpha_multiplier).clamp(0.0, 1.0) * 1000.0).round() / 1000.0;
    let mut result = Color::from_options(
        interp.space,
        [Some(comps[0]), Some(comps[1]), Some(comps[2])],
        Some(alpha),
    );
    result.flags = acc_color.flags;
    finalize(result)
}
