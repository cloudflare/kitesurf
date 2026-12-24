// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Color 4 parsing: hex, named, system, rgb/hsl/hwb, lab/lch/oklab/oklch,
//! color-mix() and light-dark().

use super::named_colors::NAMED_COLORS;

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
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex(hex);
    }
    let Some(open) = s.find('(') else {
        return parse_keyword(s);
    };
    let inner = s.strip_suffix(')')?;
    let name = s.get(..open)?.trim().to_ascii_lowercase();
    let args = inner.get(open + 1..)?;
    match name.as_str() {
        "rgb" | "rgba" => parse_rgb(args),
        "hsl" | "hsla" => parse_hsl(args),
        "hwb" => parse_hwb(args),
        "lab" => parse_lab_family(args, LabSpace::Lab),
        "lch" => parse_lab_family(args, LabSpace::Lch),
        "oklab" => parse_lab_family(args, LabSpace::Oklab),
        "oklch" => parse_lab_family(args, LabSpace::Oklch),
        "color-mix" => parse_color_mix(args, depth),
        "light-dark" => parse_light_dark(args, dark_mode, depth),
        _ => None,
    }
}

fn parse_hex(hex: &str) -> Option<ColorValue> {
    let bytes = hex.as_bytes();
    if !matches!(bytes.len(), 3 | 4 | 6 | 8) {
        return None;
    }
    let mut out = [0u8, 0, 0, 255];
    if bytes.len() <= 4 {
        for (slot, &ch) in out.iter_mut().zip(bytes) {
            *slot = (ch as char).to_digit(16)? as u8 * 17;
        }
        return Some(ColorValue::Rgba(out));
    }
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let hi = (pair[0] as char).to_digit(16)? as u8;
        let lo = (pair[1] as char).to_digit(16)? as u8;
        *slot = hi * 16 + lo;
    }
    Some(ColorValue::Rgba(out))
}

fn parse_keyword(s: &str) -> Option<ColorValue> {
    let lower = s.to_ascii_lowercase();
    let special = match lower.as_str() {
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
        .binary_search_by(|(name, _)| (*name).cmp(lower.as_str()))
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
    let t = tok.trim();
    let v = if t.eq_ignore_ascii_case("none") {
        0.0
    } else {
        t.parse::<f64>().ok()?
    };
    v.is_finite().then_some(v)
}

fn scaled(tok: &str, pct_max: f64) -> Option<f64> {
    let t = tok.trim();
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
    let t = tok.trim();
    if t.eq_ignore_ascii_case("none") {
        return Some(0.0);
    }
    let lower = t.to_ascii_lowercase();
    let (body, factor) = if let Some(v) = lower.strip_suffix("deg") {
        (v, 1.0)
    } else if let Some(v) = lower.strip_suffix("grad") {
        (v, 0.9)
    } else if let Some(v) = lower.strip_suffix("rad") {
        (v, 180.0 / std::f64::consts::PI)
    } else if let Some(v) = lower.strip_suffix("turn") {
        (v, 360.0)
    } else {
        (lower.as_str(), 1.0)
    };
    let deg = body.trim().parse::<f64>().ok()? * factor;
    deg.is_finite().then_some(deg)
}

fn split_top_level(s: &str, delim: u8) -> Vec<&str> {
    let mut parts = Vec::new();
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
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn color_args(inner: &str) -> Option<(Vec<&str>, Option<&str>)> {
    let parts = split_top_level(inner, b'/');
    let (head, slash) = match parts.as_slice() {
        [h] => (*h, None),
        [h, a] => (*h, Some(*a)),
        _ => return None,
    };
    let mut args: Vec<&str> = if head.contains(',') {
        split_top_level(head, b',')
            .into_iter()
            .map(str::trim)
            .collect()
    } else {
        head.split_ascii_whitespace().collect()
    };
    if args.len() == 4 && slash.is_none() {
        let extra = args.pop()?;
        return Some((args, Some(extra)));
    }
    (args.len() == 3).then_some((args, slash))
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

fn parse_hsl(inner: &str) -> Option<ColorValue> {
    let (parts, alpha_part) = color_args(inner)?;
    let h = hue(parts.first()?)?;
    let s = (scaled(parts.get(1)?, 100.0)? / 100.0).clamp(0.0, 1.0);
    let l = (scaled(parts.get(2)?, 100.0)? / 100.0).clamp(0.0, 1.0);
    let (r, g, b) = hsl_to_rgb(h, s, l);
    Some(rgba8(r, g, b, optional_alpha(alpha_part)?))
}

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

fn parse_color_mix(inner: &str, depth: u8) -> Option<ColorValue> {
    let parts = split_top_level(inner, b',');
    if parts.len() != 3 {
        return None;
    }
    let space_part = parts.first()?.trim();
    let rest = space_part.get(2..)?;
    if !space_part.get(..2)?.eq_ignore_ascii_case("in") || !rest.starts_with(char::is_whitespace) {
        return None;
    }
    if !is_color_space(rest.trim()) {
        return None;
    }
    let (color_a, pct_a) = split_color_pct(parts.get(1)?)?;
    let (color_b, pct_b) = split_color_pct(parts.get(2)?)?;
    let a = resolve_rgba(color_a, depth + 1)?;
    let b = resolve_rgba(color_b, depth + 1)?;
    mix_rgba(a, pct_a, b, pct_b)
}

fn is_color_space(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "srgb"
        || n == "srgb-linear"
        || n == "display-p3"
        || n == "a98-rgb"
        || n == "prophoto-rgb"
        || n == "rec2020"
        || n == "lab"
        || n == "lch"
        || n == "oklab"
        || n == "oklch"
        || n == "hsl"
        || n == "hwb"
        || n == "xyz"
        || n == "xyz-d50"
        || n == "xyz-d65"
}

fn split_color_pct(part: &str) -> Option<(&str, Option<f64>)> {
    let text = part.trim();
    let Some((head, tail)) = text.rsplit_once(char::is_whitespace) else {
        return Some((text, None));
    };
    let Some(body) = tail.trim().strip_suffix('%') else {
        return Some((text, None));
    };
    let pct = num(body)?;
    if !(0.0..=100.0).contains(&pct) || head.trim().is_empty() {
        return None;
    }
    Some((head.trim(), Some(pct)))
}

fn resolve_rgba(input: &str, depth: u8) -> Option<[u8; 4]> {
    match parse_color_depth(input, false, depth)? {
        ColorValue::Rgba(rgba) => Some(rgba),
        _ => None,
    }
}

fn mix_rgba(a: [u8; 4], pct_a: Option<f64>, b: [u8; 4], pct_b: Option<f64>) -> Option<ColorValue> {
    let (p1, p2) = match (pct_a, pct_b) {
        (None, None) => (50.0, 50.0),
        (Some(x), None) => (x, 100.0 - x),
        (None, Some(y)) => (100.0 - y, y),
        (Some(x), Some(y)) => (x, y),
    };
    let sum = p1 + p2;
    if sum <= 0.0 {
        return None;
    }
    let (w1, w2) = (p1 / sum, p2 / sum);
    let (a1, a2) = (f64::from(a[3]) / 255.0, f64::from(b[3]) / 255.0);
    let alpha = a1 * w1 + a2 * w2;
    let mut rgb = [0u8; 3];
    if alpha > 0.0 {
        for ((slot, &ca), &cb) in rgb.iter_mut().zip(&a).zip(&b) {
            let value = (f64::from(ca) * a1 * w1 + f64::from(cb) * a2 * w2) / alpha;
            *slot = to_u8(value / 255.0);
        }
    }
    let out_alpha = to_u8(alpha * (sum / 100.0).min(1.0));
    Some(ColorValue::Rgba([rgb[0], rgb[1], rgb[2], out_alpha]))
}

fn parse_light_dark(inner: &str, dark_mode: bool, depth: u8) -> Option<ColorValue> {
    let parts = split_top_level(inner, b',');
    if parts.len() != 2 {
        return None;
    }
    let light = parse_color_depth(parts.first()?.trim(), dark_mode, depth + 1)?;
    let dark = parse_color_depth(parts.get(1)?.trim(), dark_mode, depth + 1)?;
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
    }
}
