// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Computed color serialization, matching Stylo color/to_css.rs and dtoa-short.
use super::{Color, ColorSpace, IS_LEGACY_SRGB};
pub(super) fn clamp_unit(v: f32) -> u8 {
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
fn pow10(exp: u32) -> f64 {
    let (mut base, mut n, mut result) = (10.0f64, exp, 1.0f64);
    while n > 0 {
        if n & 1 != 0 {
            result *= base;
        }
        base *= base;
        n >>= 1;
    }
    result
}
fn scale(value: f64, exp: i32) -> f64 {
    if exp >= 0 {
        value * pow10(exp as u32)
    } else {
        value / pow10((-exp) as u32)
    }
}
fn shortest_digits(av: f32) -> (u32, usize, i32) {
    let x = f64::from(av);
    let (mut kk, mut norm) = (1i32, x);
    while norm >= 10.0 {
        norm /= 10.0;
        kk += 1;
    }
    while norm < 1.0 {
        norm *= 10.0;
        kk -= 1;
    }
    let (mut pow, mut last) = (1u32, (0u32, 0i32));
    for m in 1..=9usize {
        let mut n = (scale(x, m as i32 - kk) + 0.5) as u32;
        let mut k = kk;
        let hi = pow * 10;
        if n >= hi {
            n /= 10;
            k += 1;
        }
        let ok = |d: u32| scale(f64::from(d), k - m as i32) as f32 == av;
        if ok(n) {
            return (n, m, k);
        }
        if n > pow && ok(n - 1) {
            return (n - 1, m, k);
        }
        if n + 1 < hi && ok(n + 1) {
            return (n + 1, m, k);
        }
        last = (n, k);
        pow = hi;
    }
    (last.0, 9, last.1)
}
fn push_digits(out: &mut String, digits: &[u8]) {
    for &b in digits {
        out.push(b as char);
    }
}
#[inline(never)]
pub(crate) fn push_i32(out: &mut String, v: i32) {
    if v == 0 {
        out.push('0');
        return;
    }
    let mut buf = [0u8; 10];
    let (mut n, mut i) = (v.unsigned_abs(), buf.len());
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    if v < 0 {
        out.push('-');
    }
    for &b in &buf[i..] {
        out.push(b as char);
    }
}
#[inline(never)]
pub(crate) fn push_f32_css(out: &mut String, v: f32) {
    if !v.is_finite() {
        out.push_str(nonfinite(v));
        return;
    }
    if v == 0.0 {
        out.push('0');
        return;
    }
    let neg = v < 0.0;
    let av = if neg { -v } else { v };
    let (n, len, mut kk) = shortest_digits(av);
    let (mut value, mut digits_len) = (n, len);
    if len > 6 {
        let div = 10u32.pow((len - 6) as u32);
        let (first6, digit7) = (value / div, (value / (div / 10)) % 10);
        value = first6;
        digits_len = 6;
        if digit7 >= 5 {
            value += 1;
            if value == 1_000_000 {
                value = 1;
                digits_len = 1;
                kk += 1;
            }
        }
    }
    let mut buf = [0u8; 9];
    let mut t = value;
    for i in (0..digits_len).rev() {
        buf[i] = b'0' + (t % 10) as u8;
        t /= 10;
    }
    let mut len = digits_len;
    while len > 1 && buf[len - 1] == b'0' {
        len -= 1;
    }
    let digits = &buf[..len];
    if neg {
        out.push('-');
    }
    if (-5..=0).contains(&kk) {
        out.push_str("0.");
        for _ in 0..(-kk) {
            out.push('0');
        }
        push_digits(out, digits);
    } else if (1..=21).contains(&kk) {
        let k = kk as usize;
        if digits.len() <= k {
            push_digits(out, digits);
            for _ in 0..(k - digits.len()) {
                out.push('0');
            }
        } else {
            push_digits(out, &digits[..k]);
            out.push('.');
            push_digits(out, &digits[k..]);
        }
    } else {
        out.push(digits[0] as char);
        if digits.len() > 1 {
            out.push('.');
            push_digits(out, &digits[1..]);
        }
        out.push('e');
        push_i32(out, kk - 1);
    }
}
pub(crate) fn write_f32(out: &mut String, v: f32) {
    push_f32_css(out, v);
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
pub(crate) fn rounded_alpha(alpha: f32) -> f32 {
    let rounded = (alpha * 100.0).round() / 100.0;
    if clamp_unit(rounded) != clamp_unit(alpha) {
        (alpha * 1000.0).round() / 1000.0
    } else {
        rounded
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
    write_f32(out, rounded_alpha(alpha));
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
            push_i32(out, i32::from(r));
            out.push_str(", ");
            push_i32(out, i32::from(g));
            out.push_str(", ");
            push_i32(out, i32::from(b));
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
#[cfg(test)]
mod tests {
    use super::push_f32_css;
    fn css(v: f32) -> String {
        let mut out = String::new();
        push_f32_css(&mut out, v);
        out
    }
    #[test]
    fn css_float_matches_expected() {
        for (value, expected) in [
            (0.0, "0"),
            (-0.0, "0"),
            (0.5, "0.5"),
            (0.29411766, "0.294118"),
            (1.0, "1"),
            (1e-5, "0.00001"),
            (1e-7, "1e-7"),
            (123456.0, "123456"),
            (1e7, "10000000"),
            (-42.25, "-42.25"),
        ] {
            assert_eq!(css(value), expected, "value: {value}");
        }
    }
}
