// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Computed color serialization, matching Stylo color/to_css.rs and dtoa-short.
use super::{Color, ColorSpace, IS_LEGACY_SRGB};
fn clamp_unit(v: f32) -> u8 {
    (v * 255.0).round().clamp(0.0, 255.0) as u8
}
fn nonfinite(v: f32) -> &'static str {
    if v.is_nan() {
        "NaN"
    } else if v > 0.0 {
        "infinity"
    } else {
        "-infinity"
    }
}
pub(crate) fn write_f32(out: &mut String, v: f32) {
    if !v.is_finite() {
        out.push_str(nonfinite(v));
        return;
    }
    if v == 0.0 {
        out.push('0');
        return;
    }
    let (neg, av) = (v < 0.0, if v < 0.0 { -v } else { v });
    let s = format!("{:e}", av);
    let (mant, exp) = s.split_once('e').unwrap_or((s.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let mut digits: String = mant.chars().filter(|c| *c != '.').collect();
    let mut kk = exp + 1;
    if digits.len() > 6 {
        let up = digits.as_bytes()[6] >= b'5';
        digits.truncate(6);
        if up {
            let n: u32 = digits.parse().unwrap_or(0) + 1;
            if n == 1_000_000 {
                digits = "1".to_string();
                kk += 1;
            } else {
                digits = format!("{:06}", n);
            }
        }
    }
    let trimmed = digits.trim_end_matches('0');
    let digits = if trimmed.is_empty() { "0" } else { trimmed };
    if neg {
        out.push('-');
    }
    if (-5..=0).contains(&kk) {
        out.push_str("0.");
        out.push_str(&"0".repeat((-kk) as usize));
        out.push_str(digits);
    } else if (1..=21).contains(&kk) {
        let k = kk as usize;
        if digits.len() <= k {
            out.push_str(digits);
            out.push_str(&"0".repeat(k - digits.len()));
        } else {
            out.push_str(&digits[..k]);
            out.push('.');
            out.push_str(&digits[k..]);
        }
    } else {
        out.push(digits.as_bytes()[0] as char);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push_str(&(kk - 1).to_string());
    }
}
fn write_modern(out: &mut String, value: Option<f32>) {
    match value {
        None => out.push_str("none"),
        Some(v) if v.is_finite() => write_f32(out, v),
        Some(v) if v.is_nan() => out.push_str("calc(NaN)"),
        Some(v) if v.is_sign_negative() => out.push_str("calc(-infinity)"),
        Some(_) => out.push_str("calc(infinity)"),
    }
}
fn write_alpha(out: &mut String, alpha: Option<f32>, legacy: bool) {
    let Some(alpha) = alpha else {
        out.push_str(" / none");
        return;
    };
    if alpha == 1.0 {
        return;
    }
    out.push_str(if legacy { ", " } else { " / " });
    let mut rounded = (alpha * 100.0).round() / 100.0;
    rounded = if clamp_unit(rounded) != clamp_unit(alpha) {
        (alpha * 1000.0).round() / 1000.0
    } else {
        rounded
    };
    write_f32(out, rounded);
}
pub(crate) fn write_color(c: &Color, out: &mut String) {
    match c.space {
        ColorSpace::Srgb if c.flags & IS_LEGACY_SRGB != 0 => {
            if c.has_none() {
                let mut modern = *c;
                modern.flags &= !IS_LEGACY_SRGB;
                write_color(&modern, out);
                return;
            }
            let prefix = if c.alpha != 1.0 { "rgba(" } else { "rgb(" };
            out.push_str(prefix);
            let (r, g, b) = (
                clamp_unit(c.components[0]),
                clamp_unit(c.components[1]),
                clamp_unit(c.components[2]),
            );
            out.push_str(&format!("{}, {}, {}", r, g, b));
            write_alpha(out, Some(c.alpha), true);
            out.push(')');
        }
        ColorSpace::Hsl | ColorSpace::Hwb => {
            if c.flags & IS_LEGACY_SRGB != 0 {
                write_color(&c.into_srgb_legacy(), out);
            } else if c.has_none() {
                let prefix = if c.space == ColorSpace::Hsl {
                    "hsl("
                } else {
                    "hwb("
                };
                out.push_str(prefix);
                write_modern(out, c.c0());
                for comp in [c.c1(), c.c2()] {
                    out.push(' ');
                    write_modern(out, comp);
                    let percent = matches!(comp, Some(v) if v.is_finite());
                    out.push_str(if percent { "%" } else { "" });
                }
                write_alpha(out, c.alpha_opt(), false);
                out.push(')');
            } else {
                write_color(&c.convert(ColorSpace::Srgb), out);
            }
        }
        ColorSpace::Oklab | ColorSpace::Lab | ColorSpace::Oklch | ColorSpace::Lch => {
            let ok = matches!(c.space, ColorSpace::Oklab | ColorSpace::Oklch);
            out.push_str(if ok { "ok" } else { "" });
            let lab = matches!(c.space, ColorSpace::Oklab | ColorSpace::Lab);
            out.push_str(if lab { "lab(" } else { "lch(" });
            write_modern(out, c.c0());
            out.push(' ');
            write_modern(out, c.c1());
            out.push(' ');
            write_modern(out, c.c2());
            write_alpha(out, c.alpha_opt(), false);
            out.push(')');
        }
        _ => {
            out.push_str("color(");
            out.push_str(c.space.name());
            for comp in [c.c0(), c.c1(), c.c2()] {
                out.push(' ');
                write_modern(out, comp);
            }
            write_alpha(out, c.alpha_opt(), false);
            out.push(')');
        }
    }
}
