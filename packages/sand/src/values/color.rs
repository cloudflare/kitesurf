// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Color 4 parsing: hex, named, system, rgb/hsl/hwb, lab/lch/oklab/oklch,
//! color-mix() and light-dark().

use super::calc::strip_suffix_ci;
use super::named_colors::NAMED_COLORS;
use smallvec::SmallVec;

const MAX_COLOR_DEPTH: u8 = 32;

/// A parsed CSS color value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorValue {
    Rgba([u8; 4]),
    CurrentColor,
    SystemColor(&'static str),
}

/// Parse a CSS color value, resolving light-dark() against the color scheme.
pub fn parse_color(input: &str, dark_mode: bool) -> Option<ColorValue> {
    parse_color_depth(input, dark_mode, 0)
}

fn parse_color_depth(input: &str, dark_mode: bool, depth: u8) -> Option<ColorValue> {
    if depth > MAX_COLOR_DEPTH {
        return None;
    }
    let s = input.trim_ascii();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex(hex);
    }
    if s.eq_ignore_ascii_case("transparent") {
        return Some(ColorValue::Rgba([0, 0, 0, 0]));
    }
    if s.eq_ignore_ascii_case("currentcolor") {
        return Some(ColorValue::CurrentColor);
    }
    let Some(open) = s.find('(') else {
        return parse_keyword(s);
    };
    let inner = s.strip_suffix(')')?;
    let name = s.get(..open)?.trim_ascii();
    let args = inner.get(open + 1..)?;
    if name.eq_ignore_ascii_case("rgb") || name.eq_ignore_ascii_case("rgba") {
        return parse_rgb(args);
    }
    if name.eq_ignore_ascii_case("hsl") || name.eq_ignore_ascii_case("hsla") {
        return parse_hsl(args);
    }
    if name.eq_ignore_ascii_case("hwb") {
        return parse_hwb(args);
    }
    if name.eq_ignore_ascii_case("lab") {
        return parse_lab_family(args, LabSpace::Lab);
    }
    if name.eq_ignore_ascii_case("lch") {
        return parse_lab_family(args, LabSpace::Lch);
    }
    if name.eq_ignore_ascii_case("oklab") {
        return parse_lab_family(args, LabSpace::Oklab);
    }
    if name.eq_ignore_ascii_case("oklch") {
        return parse_lab_family(args, LabSpace::Oklch);
    }
    if name.eq_ignore_ascii_case("color") {
        return parse_color_function(args);
    }
    if name.eq_ignore_ascii_case("color-mix") {
        return parse_color_mix(args, dark_mode, depth);
    }
    if name.eq_ignore_ascii_case("light-dark") {
        return parse_light_dark(args, dark_mode, depth);
    }
    None
}

const fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0xFF,
    }
}

fn parse_hex(hex: &str) -> Option<ColorValue> {
    let bytes = hex.as_bytes();
    if !matches!(bytes.len(), 3 | 4 | 6 | 8) {
        return None;
    }
    let mut out = [0u8, 0, 0, 255];
    if bytes.len() <= 4 {
        for (slot, &b) in out.iter_mut().zip(bytes) {
            let n = hex_nibble(b);
            if n == 0xFF {
                return None;
            }
            *slot = n * 17;
        }
        return Some(ColorValue::Rgba(out));
    }
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let &[hi_b, lo_b] = pair else {
            return None;
        };
        let hi = hex_nibble(hi_b);
        let lo = hex_nibble(lo_b);
        if hi == 0xFF || lo == 0xFF {
            return None;
        }
        *slot = (hi << 4) | lo;
    }
    Some(ColorValue::Rgba(out))
}

fn lower_ascii<'a>(s: &str, buf: &'a mut [u8; 32]) -> Option<&'a str> {
    let bytes = s.as_bytes();
    for (slot, &b) in buf.iter_mut().zip(bytes) {
        *slot = b.to_ascii_lowercase();
    }
    std::str::from_utf8(buf.get(..bytes.len())?).ok()
}

#[cold]
#[inline(never)]
fn parse_keyword(s: &str) -> Option<ColorValue> {
    let mut buf = [0u8; 32];
    let lower = lower_ascii(s, &mut buf)?;
    let special = match lower {
        "transparent" => Some(ColorValue::Rgba([0, 0, 0, 0])),
        "currentcolor" => Some(ColorValue::CurrentColor),
        "canvas" => Some(ColorValue::SystemColor("canvas")),
        "canvastext" => Some(ColorValue::SystemColor("canvastext")),
        "linktext" => Some(ColorValue::SystemColor("linktext")),
        "visitedtext" => Some(ColorValue::SystemColor("visitedtext")),
        "activetext" => Some(ColorValue::SystemColor("activetext")),
        "buttonface" => Some(ColorValue::SystemColor("buttonface")),
        "buttontext" => Some(ColorValue::SystemColor("buttontext")),
        "field" => Some(ColorValue::SystemColor("field")),
        "fieldtext" => Some(ColorValue::SystemColor("fieldtext")),
        "graytext" => Some(ColorValue::SystemColor("graytext")),
        "highlight" => Some(ColorValue::SystemColor("highlight")),
        "highlighttext" => Some(ColorValue::SystemColor("highlighttext")),
        "mark" => Some(ColorValue::SystemColor("mark")),
        "marktext" => Some(ColorValue::SystemColor("marktext")),
        _ => None,
    };
    if special.is_some() {
        return special;
    }
    let idx = NAMED_COLORS
        .binary_search_by(|(name, _)| (*name).cmp(lower))
        .ok()?;
    let hex = NAMED_COLORS.get(idx)?.1;
    Some(ColorValue::Rgba([
        (hex >> 16) as u8,
        (hex >> 8) as u8,
        hex as u8,
        255,
    ]))
}

fn num(tok: &str) -> Option<f64> {
    let t = tok.trim_ascii();
    let v = if t.eq_ignore_ascii_case("none") {
        0.0
    } else {
        t.parse::<f64>().ok()?
    };
    v.is_finite().then_some(v)
}

fn scaled(tok: &str, pct_max: f64) -> Option<f64> {
    let t = tok.trim_ascii();
    let v = match t.strip_suffix('%') {
        Some(rest) => num(rest)? / 100.0 * pct_max,
        None => num(t)?,
    };
    v.is_finite().then_some(v)
}

fn optional_alpha(part: Option<&str>) -> Option<f64> {
    let value = match part {
        Some(tok) => scaled(tok, 1.0)?,
        None => 1.0,
    };
    Some(value.clamp(0.0, 1.0))
}

fn hue(tok: &str) -> Option<f64> {
    let t = tok.trim_ascii();
    if t.eq_ignore_ascii_case("none") {
        return Some(0.0);
    }
    let (body, factor) = if let Some(v) = strip_suffix_ci(t, "deg") {
        (v, 1.0)
    } else if let Some(v) = strip_suffix_ci(t, "grad") {
        (v, 0.9)
    } else if let Some(v) = strip_suffix_ci(t, "rad") {
        (v, 180.0 / std::f64::consts::PI)
    } else if let Some(v) = strip_suffix_ci(t, "turn") {
        (v, 360.0)
    } else {
        (t, 1.0)
    };
    let deg = body.trim_ascii().parse::<f64>().ok()? * factor;
    deg.is_finite().then_some(deg)
}

fn split_top_level(s: &str, delim: u8) -> SmallVec<[&str; 4]> {
    let mut parts: SmallVec<[&str; 4]> = SmallVec::new();
    let mut depth = 0i32;
    let mut quote = 0u8;
    let mut start = 0;
    for (i, c) in s.bytes().enumerate() {
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
            continue;
        }
        match c {
            b'"' | b'\'' => quote = c,
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if depth == 0 && c == delim => {
                parts.push(s.get(start..i).unwrap_or_default());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(s.get(start..).unwrap_or_default());
    parts
}

fn color_args(inner: &str) -> Option<([&str; 3], Option<&str>)> {
    let (head, slash) = match inner.split_once('/') {
        Some((h, a)) => (h, Some(a)),
        None => (inner, None),
    };
    let mut parts = [""; 4];
    let mut len = 0;
    if head.contains(',') {
        for part in head.split(',') {
            *parts.get_mut(len)? = part.trim_ascii();
            len += 1;
        }
    } else {
        for part in head.split_ascii_whitespace() {
            *parts.get_mut(len)? = part;
            len += 1;
        }
    }
    let alpha = if slash.is_none() && len == 4 {
        len = 3;
        Some(parts[3])
    } else {
        slash
    };
    (len == 3).then_some(([parts[0], parts[1], parts[2]], alpha))
}

fn parse_rgb(inner: &str) -> Option<ColorValue> {
    let (parts, alpha_part) = color_args(inner)?;
    let mut rgb = [0u8; 3];
    for (slot, tok) in rgb.iter_mut().zip(parts) {
        *slot = scaled(tok, 255.0)?.clamp(0.0, 255.0).round() as u8;
    }
    Some(ColorValue::Rgba([
        rgb[0],
        rgb[1],
        rgb[2],
        to_u8(optional_alpha(alpha_part)?),
    ]))
}

#[cold]
#[inline(never)]
fn parse_hsl(inner: &str) -> Option<ColorValue> {
    let (parts, alpha_part) = color_args(inner)?;
    let h = hue(parts.first()?)?;
    let s = (scaled(parts.get(1)?, 100.0)? / 100.0).clamp(0.0, 1.0);
    let l = (scaled(parts.get(2)?, 100.0)? / 100.0).clamp(0.0, 1.0);
    let (r, g, b) = hsl_to_rgb(h, s, l);
    Some(rgba8(r, g, b, optional_alpha(alpha_part)?))
}

#[cold]
#[inline(never)]
fn parse_hwb(inner: &str) -> Option<ColorValue> {
    let (parts, alpha_part) = color_args(inner)?;
    let h = hue(parts.first()?)?;
    let w = (scaled(parts.get(1)?, 100.0)? / 100.0).max(0.0);
    let b = (scaled(parts.get(2)?, 100.0)? / 100.0).max(0.0);
    let (r, g, bl) = hwb_to_rgb(h, w, b);
    Some(rgba8(r, g, bl, optional_alpha(alpha_part)?))
}

#[derive(Clone, Copy)]
enum LabSpace {
    Lab,
    Lch,
    Oklab,
    Oklch,
}

#[cold]
#[inline(never)]
fn parse_lab_family(inner: &str, space: LabSpace) -> Option<ColorValue> {
    let (parts, alpha_part) = color_args(inner)?;
    let (max_l, max_c, polar, oklab) = match space {
        LabSpace::Lab => (100.0, 125.0, false, false),
        LabSpace::Lch => (100.0, 150.0, true, false),
        LabSpace::Oklab => (1.0, 0.4, false, true),
        LabSpace::Oklch => (1.0, 0.4, true, true),
    };
    let l = scaled(parts.first()?, max_l)?.clamp(0.0, max_l);
    let c1 = scaled(parts.get(1)?, max_c)?;
    let (a, b) = if polar {
        let radians = hue(parts.get(2)?)?.to_radians();
        let chroma = c1.max(0.0);
        (chroma * radians.cos(), chroma * radians.sin())
    } else {
        (c1, scaled(parts.get(2)?, max_c)?)
    };
    let alpha = optional_alpha(alpha_part)?;
    let (r, g, bl) = if oklab {
        oklab_to_srgb(l, a, b)
    } else {
        lab_to_srgb(l, a, b)
    };
    Some(rgba8(r, g, bl, alpha))
}

#[rustfmt::skip]
fn mix_space(s: &str) -> Option<&'static str> {
    const SPACES: [&str; 8] = ["srgb", "srgb-linear", "oklab", "oklch", "lab", "lch", "hsl", "hwb"];
    SPACES.iter().copied().find(|name| s.eq_ignore_ascii_case(name))
}

#[rustfmt::skip]
fn hue_method(s: &str) -> Option<&'static str> {
    const METHODS: [&str; 4] = ["shorter", "longer", "increasing", "decreasing"];
    METHODS.iter().copied().find(|name| s.eq_ignore_ascii_case(name))
}

#[rustfmt::skip]
fn parse_mix_space(part: &str) -> Option<(&'static str, &'static str)> {
    let mut words = part.split_ascii_whitespace();
    if !words.next()?.eq_ignore_ascii_case("in") { return None; }
    let space = mix_space(words.next()?)?;
    let method = match words.next() {
        None => "shorter",
        Some(kind) => {
            if !words.next()?.eq_ignore_ascii_case("hue") || words.next().is_some() { return None; }
            hue_method(kind)?
        }
    };
    Some((space, method))
}

#[cold]
#[inline(never)]
fn parse_color_mix(inner: &str, dark_mode: bool, depth: u8) -> Option<ColorValue> {
    let parts = split_top_level(inner, b',');
    if parts.len() != 3 {
        return None;
    }
    let (space, method) = parse_mix_space(parts.first()?.trim_ascii())?;
    let (color_a, pct_a) = split_color_pct(parts.get(1)?)?;
    let (color_b, pct_b) = split_color_pct(parts.get(2)?)?;
    let a = resolve_rgba(color_a, dark_mode, depth + 1)?;
    let b = resolve_rgba(color_b, dark_mode, depth + 1)?;
    mix_colors(space, method, a, pct_a, b, pct_b)
}

fn split_color_pct(part: &str) -> Option<(&str, Option<f64>)> {
    let text = part.trim_ascii();
    let Some((head, tail)) = text.rsplit_once(char::is_whitespace) else {
        return Some((text, None));
    };
    let Some(body) = tail.trim_ascii().strip_suffix('%') else {
        return Some((text, None));
    };
    let pct = num(body)?;
    if !(0.0..=100.0).contains(&pct) || head.trim_ascii().is_empty() {
        return None;
    }
    Some((head.trim_ascii(), Some(pct)))
}

fn resolve_rgba(input: &str, dark_mode: bool, depth: u8) -> Option<[u8; 4]> {
    match parse_color_depth(input, dark_mode, depth)? {
        ColorValue::Rgba(rgba) => Some(rgba),
        _ => None,
    }
}

#[rustfmt::skip]
fn interpolate_hue(h1: f64, h2: f64, w2: f64, method: &str) -> f64 {
    let h1 = h1.rem_euclid(360.0);
    let raw = h2.rem_euclid(360.0) - h1;
    let short = raw - 360.0 * (raw > 180.0) as u8 as f64 + 360.0 * (raw < -180.0) as u8 as f64;
    let dh = match method {
        "longer" => short + 360.0 * ((short <= 0.0) as u8 as f64 - (short > 0.0 && short < 180.0) as u8 as f64),
        "increasing" => raw.rem_euclid(360.0), "decreasing" => -((-raw).rem_euclid(360.0)), _ => short,
    };
    (h1 + dh * w2).rem_euclid(360.0)
}

#[rustfmt::skip]
fn mix_colors(space: &str, method: &str, a: [u8; 4], pct_a: Option<f64>, b: [u8; 4], pct_b: Option<f64>) -> Option<ColorValue> {
    let p1 = pct_a.unwrap_or(100.0 - pct_b.unwrap_or(50.0));
    let p2 = pct_b.unwrap_or(100.0 - p1);
    let sum = p1 + p2;
    if sum <= 0.0 { return None; }
    let (w1, w2) = (p1 / sum, p2 / sum);
    let (a1, a2) = (f64::from(a[3]) / 255.0, f64::from(b[3]) / 255.0);
    let alpha = a1 * w1 + a2 * w2;
    if alpha <= 0.0 { return Some(ColorValue::Rgba([0, 0, 0, 0])); }
    let ca = srgb_to_space(space, [a[0], a[1], a[2]].map(|v| f64::from(v) / 255.0));
    let cb = srgb_to_space(space, [b[0], b[1], b[2]].map(|v| f64::from(v) / 255.0));
    let hue = match space { "lch" | "oklch" => Some(2), "hsl" | "hwb" => Some(0), _ => None };
    let mut out = [0.0; 3];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = if Some(i) == hue { interpolate_hue(ca[i], cb[i], w2, method) } else { (ca[i] * a1 * w1 + cb[i] * a2 * w2) / alpha };
    }
    let rgb = space_to_srgb(space, out);
    let out_alpha = alpha * (sum / 100.0).min(1.0);
    Some(rgba8(rgb[0], rgb[1], rgb[2], out_alpha))
}

#[cold]
#[inline(never)]
#[rustfmt::skip]
fn parse_color_function(inner: &str) -> Option<ColorValue> {
    let parts = split_top_level(inner, b'/');
    let (head, alpha) = match parts.as_slice() { [h] => (*h, None), [h, a] => (*h, Some(*a)), _ => return None };
    let mut toks = head.split_ascii_whitespace();
    let mut buf = [0u8; 32];
    let space = lower_ascii(toks.next()?, &mut buf)?;
    let rgb = [scaled(toks.next()?, 1.0)?, scaled(toks.next()?, 1.0)?, scaled(toks.next()?, 1.0)?];
    if toks.next().is_some() { return None; }
    let out = color_to_srgb(space, rgb)?;
    Some(rgba8(out[0], out[1], out[2], optional_alpha(alpha)?))
}

#[rustfmt::skip]
fn color_to_srgb(space: &str, rgb: [f64; 3]) -> Option<[f64; 3]> {
    let xyz = match space {
        "srgb" => return Some(rgb), "srgb-linear" => return Some(rgb.map(srgb_encode)),
        "xyz" | "xyz-d65" => rgb, "xyz-d50" => mul3(D50_TO_D65, rgb),
        "display-p3" => mul3(LIN_P3_TO_XYZ, rgb.map(srgb_decode)),
        "a98-rgb" => mul3(LIN_A98_TO_XYZ, rgb.map(|v| signed_pow(v, 563.0 / 256.0))),
        "prophoto-rgb" => mul3(D50_TO_D65, mul3(PROPHOTO, rgb.map(prophoto_decode))),
        "rec2020" => mul3(LIN_REC2020_TO_XYZ, rgb.map(rec2020_decode)), _ => return None,
    };
    Some(mul3(XYZ_TO_LIN_SRGB, xyz).map(srgb_encode))
}

fn mul3(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

fn signed_pow(v: f64, exp: f64) -> f64 {
    v.signum() * v.abs().powf(exp)
}

#[rustfmt::skip]
fn prophoto_decode(v: f64) -> f64 {
    if v.abs() <= 16.0 / 512.0 { v / 16.0 } else { signed_pow(v, 1.8) }
}

#[rustfmt::skip]
fn rec2020_decode(v: f64) -> f64 {
    const ALPHA: f64 = 1.09929682680944;
    let a = v.abs();
    if a < 0.018053968510807 * 4.5 { v / 4.5 } else { v.signum() * ((a + ALPHA - 1.0) / ALPHA).powf(1.0 / 0.45) }
}

#[rustfmt::skip]
mod matrices {
    pub(super) const LIN_P3_TO_XYZ: [[f64; 3]; 3] = [[608311.0 / 1250200.0, 189793.0 / 714400.0, 198249.0 / 1000160.0], [35783.0 / 156275.0, 247089.0 / 357200.0, 198249.0 / 2500400.0], [0.0, 32229.0 / 714400.0, 5220557.0 / 5000800.0]];
    pub(super) const LIN_A98_TO_XYZ: [[f64; 3]; 3] = [[573536.0 / 994567.0, 263643.0 / 1420810.0, 187206.0 / 994567.0], [591459.0 / 1989134.0, 6239551.0 / 9945670.0, 374412.0 / 4972835.0], [53769.0 / 1989134.0, 351524.0 / 4972835.0, 4929758.0 / 4972835.0]];
    pub(super) const PROPHOTO: [[f64; 3]; 3] = [[0.7977604896723027, 0.13518583717574031, 0.0313493495815248], [0.2880711282292934, 0.7118432178101014, 0.00008565396060525902], [0.0, 0.0, 0.8251046025104601]];
    pub(super) const LIN_REC2020_TO_XYZ: [[f64; 3]; 3] = [[63426534.0 / 99577255.0, 20160776.0 / 139408157.0, 47086771.0 / 278816314.0], [26158966.0 / 99577255.0, 472592308.0 / 697040785.0, 8267143.0 / 139408157.0], [0.0, 19567812.0 / 697040785.0, 295819943.0 / 278816314.0]];
    pub(super) const LIN_SRGB_TO_XYZ: [[f64; 3]; 3] = [[0.4123907992659595, 0.357584339383878, 0.1804807884018343], [0.21263900587151036, 0.715168678767756, 0.07219231536073371], [0.01933081871559185, 0.11919477979462599, 0.9505321522496607]];
    pub(super) const XYZ_TO_LIN_SRGB: [[f64; 3]; 3] = [[3.2409699419045226, -1.537383177570094, -0.4986107602930034], [-0.9692436362808796, 1.8759675015077202, 0.04155505740717559], [0.05563007969699366, -0.20397695888897652, 1.0569715142428786]];
    pub(super) const D50_TO_D65: [[f64; 3]; 3] = [[0.9554734527042182, -0.023098536874261423, 0.0632593086610217], [-0.028369706963208136, 1.0099954580058226, 0.021041398966943008], [0.012314001688319899, -0.020507696433477912, 1.3303659366080753]];
    pub(super) const D65_TO_D50: [[f64; 3]; 3] = [[1.0479298208405488, 0.022946793341019088, -0.05019222954313557], [0.029627815688159344, 0.990434484573249, -0.01707382502938514], [-0.009243058152591178, 0.015055144896577895, 0.7518742899580008]];
}

use matrices::*;

fn parse_light_dark(inner: &str, dark_mode: bool, depth: u8) -> Option<ColorValue> {
    let parts = split_top_level(inner, b',');
    if parts.len() != 2 {
        return None;
    }
    let light = parse_color_depth(parts.first()?.trim_ascii(), dark_mode, depth + 1)?;
    let dark = parse_color_depth(parts.get(1)?.trim_ascii(), dark_mode, depth + 1)?;
    Some(if dark_mode { dark } else { light })
}

fn to_u8(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn srgb_encode(c: f64) -> f64 {
    let sign = if c < 0.0 { -1.0 } else { 1.0 };
    let a = c.abs();
    if a <= 0.0031308 {
        sign * 12.92 * a
    } else {
        sign * (1.055 * a.powf(1.0 / 2.4) - 0.055)
    }
}

fn rgba8(r: f64, g: f64, b: f64, alpha: f64) -> ColorValue {
    ColorValue::Rgba([to_u8(r), to_u8(g), to_u8(b), to_u8(alpha)])
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    let hp = h.rem_euclid(360.0) / 60.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    (r + m, g + m, b + m)
}

fn hwb_to_rgb(h: f64, w: f64, b: f64) -> (f64, f64, f64) {
    if w + b >= 1.0 {
        let gray = w / (w + b);
        return (gray, gray, gray);
    }
    let (r, g, bl) = hsl_to_rgb(h, 1.0, 0.5);
    let f = 1.0 - w - b;
    (r * f + w, g * f + w, bl * f + w)
}

fn lab_to_srgb(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let fy = (l + 16.0) / 116.0;
    let fx = a / 500.0 + fy;
    let fz = fy - b / 200.0;
    let pivot = |cube: f64, lin: f64| {
        if cube > 0.008856451679 {
            cube
        } else {
            (116.0 * lin - 16.0) / 903.296296296
        }
    };
    let xr = pivot(fx.powi(3), fx) * 0.96422;
    let yr = if l > 8.0 {
        fy.powi(3)
    } else {
        l / 903.296296296
    };
    let zr = pivot(fz.powi(3), fz) * 0.82521;
    let x = 0.9554734527042182 * xr - 0.023098536874261423 * yr + 0.0632593086610217 * zr;
    let y = -0.028369706963208136 * xr + 1.0099954580058226 * yr + 0.021041398966943008 * zr;
    let z = 0.012314001688319899 * xr - 0.020507696433477912 * yr + 1.3303659366080753 * zr;
    let r = 3.2409699419045226 * x - 1.537383177570094 * y - 0.4986107602930034 * z;
    let g = -0.9692436362808796 * x + 1.8759675015077202 * y + 0.04155505740717559 * z;
    let bl = 0.05563007969699366 * x - 0.20397695888897652 * y + 1.0569715142428786 * z;
    (srgb_encode(r), srgb_encode(g), srgb_encode(bl))
}

fn oklab_to_srgb(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let l_ = l + 0.3963377774 * a + 0.2158037573 * b;
    let m_ = l - 0.1055613458 * a - 0.0638541728 * b;
    let s_ = l - 0.0894841775 * a - 1.2914855480 * b;
    let (ll, mm, ss) = (l_.powi(3), m_.powi(3), s_.powi(3));
    let r = 4.0767416621 * ll - 3.3077115913 * mm + 0.2309699292 * ss;
    let g = -1.2684380046 * ll + 2.6097574011 * mm - 0.3413193965 * ss;
    let bl = -0.0041960863 * ll - 0.7034186147 * mm + 1.7076147010 * ss;
    (srgb_encode(r), srgb_encode(g), srgb_encode(bl))
}

#[rustfmt::skip]
fn srgb_decode(c: f64) -> f64 {
    let a = c.abs();
    if a <= 0.04045 { c / 12.92 } else { c.signum() * ((a + 0.055) / 1.055).powf(2.4) }
}

#[rustfmt::skip]
fn lin_to_oklab(lin: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = lin;
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s, 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s, 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s]
}

#[rustfmt::skip]
fn lab_f(t: f64) -> f64 {
    if t > 0.008856451679 { t.cbrt() } else { (903.296296296 * t + 16.0) / 116.0 }
}

#[rustfmt::skip]
fn xyz_to_lab(xyz: [f64; 3]) -> [f64; 3] {
    let d50 = mul3(D65_TO_D50, xyz);
    let (fx, fy, fz) = (lab_f(d50[0] / 0.96422), lab_f(d50[1]), lab_f(d50[2] / 0.82521));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

#[rustfmt::skip]
fn rgb_to_hsl([r, g, b]: [f64; 3]) -> [f64; 3] {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 { return [0.0, 0.0, l]; }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r { (g - b) / d + 6.0 * (g < b) as u8 as f64 } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
    [(h * 60.0).rem_euclid(360.0), s, l]
}

#[rustfmt::skip]
fn rgb_to_hwb(rgb: [f64; 3]) -> [f64; 3] {
    let (w, b) = (rgb[0].min(rgb[1]).min(rgb[2]), 1.0 - rgb[0].max(rgb[1]).max(rgb[2]));
    [rgb_to_hsl(rgb)[0], w, b]
}

#[rustfmt::skip]
fn polar_ab(chroma: f64, hue_deg: f64) -> (f64, f64) {
    let radians = hue_deg.to_radians();
    (chroma * radians.cos(), chroma * radians.sin())
}

#[rustfmt::skip]
fn to_polar([l, a, b]: [f64; 3]) -> [f64; 3] { [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)] }

#[rustfmt::skip]
fn srgb_to_space(space: &str, rgb: [f64; 3]) -> [f64; 3] {
    let lin = rgb.map(srgb_decode);
    match space {
        "srgb" => rgb, "srgb-linear" => lin, "hsl" => rgb_to_hsl(rgb), "hwb" => rgb_to_hwb(rgb),
        "oklab" => lin_to_oklab(lin), "oklch" => to_polar(lin_to_oklab(lin)),
        "lab" => xyz_to_lab(mul3(LIN_SRGB_TO_XYZ, lin)), _ => to_polar(xyz_to_lab(mul3(LIN_SRGB_TO_XYZ, lin))),
    }
}

#[rustfmt::skip]
fn to_arr((r, g, b): (f64, f64, f64)) -> [f64; 3] { [r, g, b] }

#[rustfmt::skip]
fn space_to_srgb(space: &str, c: [f64; 3]) -> [f64; 3] {
    let (a, b) = if matches!(space, "oklch" | "lch") { polar_ab(c[1], c[2]) } else { (c[1], c[2]) };
    match space {
        "srgb" => c, "srgb-linear" => c.map(srgb_encode),
        "oklab" | "oklch" => to_arr(oklab_to_srgb(c[0], a, b)),
        "lab" | "lch" => to_arr(lab_to_srgb(c[0], a, b)),
        "hsl" => to_arr(hsl_to_rgb(c[0], c[1], c[2])), _ => to_arr(hwb_to_rgb(c[0], c[1], c[2])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba(input: &str) -> Option<[u8; 4]> {
        match parse_color(input, false)? {
            ColorValue::Rgba(v) => Some(v),
            _ => None,
        }
    }

    #[test]
    fn hex_named_and_keywords() {
        assert_eq!(rgba("#f00"), Some([255, 0, 0, 255]));
        assert_eq!(rgba("#ff000080"), Some([255, 0, 0, 128]));
        assert_eq!(rgba("#0f08"), Some([0, 255, 0, 136]));
        assert_eq!(rgba("rebeccapurple"), Some([102, 51, 153, 255]));
        assert_eq!(rgba("transparent"), Some([0, 0, 0, 0]));
        assert_eq!(
            parse_color("currentColor", false),
            Some(ColorValue::CurrentColor)
        );
        assert_eq!(
            parse_color("CanvasText", false),
            Some(ColorValue::SystemColor("canvastext"))
        );
        assert_eq!(rgba("notacolor"), None);
    }

    #[test]
    fn rgb_hsl_and_hwb() {
        assert_eq!(rgba("rgb(255, 0, 0)"), Some([255, 0, 0, 255]));
        assert_eq!(rgba("rgba(0, 0, 255, 0.5)"), Some([0, 0, 255, 128]));
        assert_eq!(rgba("rgb(100% 0% 0% / 50%)"), Some([255, 0, 0, 128]));
        assert_eq!(rgba("hsl(120, 100%, 50%)"), Some([0, 255, 0, 255]));
        assert_eq!(rgba("hsl(0.5turn 100% 50%)"), Some([0, 255, 255, 255]));
        assert_eq!(rgba("hwb(0 0% 0%)"), Some([255, 0, 0, 255]));
        assert_eq!(rgba("hwb(0 50% 50%)"), Some([128, 128, 128, 255]));
    }

    #[test]
    fn lab_family_mix_and_light_dark() {
        assert_eq!(rgba("lab(100 0 0)"), Some([255, 255, 255, 255]));
        assert_eq!(rgba("oklab(0 0 0)"), Some([0, 0, 0, 255]));
        assert_eq!(
            rgba("oklch(0.627955 0.257683 29.2339)"),
            Some([255, 0, 0, 255])
        );
        assert_eq!(rgba("lch(100 0 0)"), Some([255, 255, 255, 255]));
        assert_eq!(rgba("oklab(1 0 0)"), Some([255, 255, 255, 255]));
        assert_eq!(
            rgba("color-mix(in srgb, red 50%, blue)"),
            Some([128, 0, 128, 255])
        );
        assert_eq!(
            rgba("color-mix(in srgb, #ff0000 25%, #0000ff 75%)"),
            Some([64, 0, 191, 255])
        );
        let light = parse_color("light-dark(white, black)", false);
        assert_eq!(light, Some(ColorValue::Rgba([255, 255, 255, 255])));
        let dark = parse_color("light-dark(white, black)", true);
        assert_eq!(dark, Some(ColorValue::Rgba([0, 0, 0, 255])));
        let mixed_dark = parse_color(
            "color-mix(in srgb, light-dark(white, black) 50%, red)",
            true,
        );
        assert_eq!(mixed_dark, Some(ColorValue::Rgba([128, 0, 0, 255])));
        let mixed_light = parse_color(
            "color-mix(in srgb, light-dark(white, black) 50%, red)",
            false,
        );
        assert_eq!(mixed_light, Some(ColorValue::Rgba([255, 128, 128, 255])));
    }

    #[test]
    fn color_function_and_color_mix_spaces() {
        assert_eq!(rgba("color(srgb 1 0 0 / 50%)"), Some([255, 0, 0, 128]));
        assert_eq!(
            rgba("color(srgb-linear 0.5 0.5 0.5)"),
            Some([188, 188, 188, 255])
        );
        assert_eq!(rgba("color(display-p3 1 0 0)"), Some([255, 0, 0, 255]));
        assert_eq!(
            rgba("color(display-p3 0.5 0.5 0.5)"),
            Some([128, 128, 128, 255])
        );
        assert_eq!(rgba("color(xyz 0 0 0)"), Some([0, 0, 0, 255]));
        assert_eq!(rgba("color(unknown 1 0 0)"), None);
        assert_eq!(
            rgba("color-mix(in oklch, red, blue)"),
            Some([186, 0, 194, 255])
        );
        assert_eq!(
            rgba("color-mix(in oklch, white, black)"),
            Some([99, 99, 99, 255])
        );
        assert_eq!(
            rgba("color-mix(in hsl, red, blue)"),
            Some([255, 0, 255, 255])
        );
        assert_eq!(
            rgba("color-mix(in hsl longer hue, red, blue)"),
            Some([0, 255, 0, 255])
        );
    }
}
