// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parsers and writers for CSS filter lists and background images.

use super::serialize::{fmt_num, push_color};
use super::shapes::{
    function, parse_angle_deg, parse_px_length, parse_px_nonneg, parse_url, single_arg,
    split_tokens, Sep,
};
use crate::computed::types::{LengthPct, Rgba8};
use crate::limits::StyleLimits;
use crate::values::calc::{
    eval_number_or_percentage, parse_length_or_pct, strip_prefix_ci, EvalContext, ResolvedLengthPct,
};
use crate::values::color::{parse_color, ColorValue};

const MAX_GRADIENT_STOPS: usize = 256;

struct Env<'a>(&'a EvalContext, bool, &'a StyleLimits);

#[derive(Clone, Debug, PartialEq)]
pub enum FilterOp {
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    DropShadow {
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        color: Option<Rgba8>,
    },
    Url(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientStop {
    pub color: Option<Rgba8>,
    pub position: Option<LengthPct>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BgImage {
    None,
    Url(String),
    LinearGradient {
        angle_deg: f32,
        stops: Vec<GradientStop>,
        repeating: bool,
    },
    RadialGradient {
        stops: Vec<GradientStop>,
        repeating: bool,
    },
    ConicGradient {
        from_deg: f32,
        stops: Vec<GradientStop>,
        repeating: bool,
    },
}

#[cold]
#[inline(never)]
pub fn parse_filter_list(
    input: &str,
    ctx: &EvalContext,
    dark_mode: bool,
    limits: &StyleLimits,
) -> Option<Vec<FilterOp>> {
    let trimmed = input.trim_ascii();
    (!trimmed.is_empty()).then_some(())?;
    if trimmed.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let env = Env(ctx, dark_mode, limits);
    let mut ops = Vec::new();
    for token in split_tokens(trimmed, Sep::Whitespace, limits, false)? {
        if let Some(url) = parse_url(token) {
            ops.push(FilterOp::Url(url));
        } else {
            ops.push(filter_token(token, &env)?);
        }
    }
    Some(ops)
}

#[cold]
#[inline(never)]
fn filter_token(token: &str, env: &Env) -> Option<FilterOp> {
    let (name, args) = function(token)?;
    let empty = args.trim_ascii().is_empty();
    let op = if name.eq_ignore_ascii_case("blur") {
        let value = if empty {
            0.0
        } else {
            parse_px_nonneg(single_arg(args)?, env.0, env.2)?
        };
        FilterOp::Blur(value)
    } else if name.eq_ignore_ascii_case("brightness") {
        FilterOp::Brightness(factor(args, env, empty, false)?)
    } else if name.eq_ignore_ascii_case("contrast") {
        FilterOp::Contrast(factor(args, env, empty, false)?)
    } else if name.eq_ignore_ascii_case("saturate") {
        FilterOp::Saturate(factor(args, env, empty, false)?)
    } else if name.eq_ignore_ascii_case("grayscale") {
        FilterOp::Grayscale(factor(args, env, empty, true)?)
    } else if name.eq_ignore_ascii_case("invert") {
        FilterOp::Invert(factor(args, env, empty, true)?)
    } else if name.eq_ignore_ascii_case("opacity") {
        FilterOp::Opacity(factor(args, env, empty, true)?)
    } else if name.eq_ignore_ascii_case("sepia") {
        FilterOp::Sepia(factor(args, env, empty, true)?)
    } else if name.eq_ignore_ascii_case("hue-rotate") {
        let value = if empty {
            0.0
        } else {
            parse_angle_deg(single_arg(args)?, env.0, env.2)?
        };
        FilterOp::HueRotate(value)
    } else if name.eq_ignore_ascii_case("drop-shadow") {
        drop_shadow(args, env)?
    } else {
        return None;
    };
    Some(op)
}

fn number_or_percentage(token: &str, env: &Env) -> Option<f32> {
    let value = eval_number_or_percentage(token.trim_ascii(), env.0, env.2)?;
    let narrowed = value as f32;
    narrowed.is_finite().then_some(narrowed)
}

fn factor(args: &str, env: &Env, empty: bool, zero_to_one: bool) -> Option<f32> {
    if empty {
        return Some(1.0);
    }
    let token = single_arg(args)?;
    let value = number_or_percentage(token, env)?;
    if value < 0.0 && !token.contains('(') {
        return None;
    }
    if zero_to_one {
        Some(value.clamp(0.0, 1.0))
    } else {
        Some(value.max(0.0))
    }
}

#[cold]
#[inline(never)]
fn drop_shadow(args: &str, env: &Env) -> Option<FilterOp> {
    let tokens = split_tokens(args, Sep::Whitespace, env.2, false)?;
    if tokens.is_empty() {
        return None;
    }
    let (mut idx, mut color, mut color_set) = (0usize, None, false);
    if let Some(value) = parse_color(tokens[0], env.1) {
        color = match value {
            ColorValue::Rgba(channels) => Some(Rgba8(channels)),
            _ => None,
        };
        color_set = true;
        idx = 1;
    }
    let offset_x = parse_px_length(tokens.get(idx)?, env.0, env.2)?;
    let offset_y = parse_px_length(tokens.get(idx + 1)?, env.0, env.2)?;
    idx += 2;
    let mut blur = 0.0;
    if let Some(token) = tokens.get(idx) {
        if let Some(value) = parse_px_nonneg(token, env.0, env.2) {
            blur = value;
            idx += 1;
        }
    }
    if !color_set && idx < tokens.len() {
        if let Some(value) = parse_color(tokens[idx], env.1) {
            color = match value {
                ColorValue::Rgba(channels) => Some(Rgba8(channels)),
                _ => None,
            };
            idx += 1;
        }
    }
    (idx == tokens.len()).then_some(FilterOp::DropShadow {
        offset_x,
        offset_y,
        blur,
        color,
    })
}

fn length(token: &str, env: &Env) -> Option<LengthPct> {
    let s = token.trim_ascii();
    if s == "0" || s == "-0" {
        return Some(LengthPct::Px(0.0));
    }
    Some(match parse_length_or_pct(s, env.0, env.2)? {
        ResolvedLengthPct::Px(px) => LengthPct::Px(px),
        ResolvedLengthPct::Pct(pct) => LengthPct::Pct(pct),
        ResolvedLengthPct::Calc { px, pct } => LengthPct::Calc { px, pct },
    })
}

#[cold]
#[inline(never)]
pub fn parse_background_images(
    input: &str,
    ctx: &EvalContext,
    dark_mode: bool,
    limits: &StyleLimits,
) -> Option<Vec<BgImage>> {
    let trimmed = input.trim_ascii();
    (!trimmed.is_empty()).then_some(())?;
    let env = Env(ctx, dark_mode, limits);
    let mut images = Vec::new();
    for layer in split_tokens(trimmed, Sep::Comma, limits, false)? {
        images.push(bg_layer(layer, &env)?);
    }
    Some(images)
}

#[cold]
#[inline(never)]
fn bg_layer(layer: &str, env: &Env) -> Option<BgImage> {
    let s = layer.trim_ascii();
    if s.eq_ignore_ascii_case("none") {
        return Some(BgImage::None);
    }
    if let Some(url) = parse_url(s) {
        return Some(BgImage::Url(url));
    }
    let (name, args) = function(s)?;
    let (repeating, base) = match strip_prefix_ci(name, "repeating-") {
        Some(rest) => (true, rest),
        None => (false, name),
    };
    gradient(base, args, repeating, env)
}

#[derive(Clone, Copy)]
enum GradientKind {
    Linear,
    Radial,
    Conic,
}

fn gradient_kind(kind: &str) -> Option<GradientKind> {
    if kind.eq_ignore_ascii_case("linear-gradient") {
        return Some(GradientKind::Linear);
    }
    if kind.eq_ignore_ascii_case("radial-gradient") {
        return Some(GradientKind::Radial);
    }
    kind.eq_ignore_ascii_case("conic-gradient")
        .then_some(GradientKind::Conic)
}

#[cold]
#[inline(never)]
fn gradient(kind: &str, args: &str, repeating: bool, env: &Env) -> Option<BgImage> {
    let kind = gradient_kind(kind)?;
    let parts = split_tokens(args, Sep::Comma, env.2, false)?;
    let first = *parts.first()?;
    let (angle_deg, rest) = match kind {
        GradientKind::Linear => match linear_dir(first, env) {
            Some(value) => (value, parts.get(1..)?),
            None => (180.0, &parts[..]),
        },
        GradientKind::Radial => {
            let rest = if stop(first, env).is_some() {
                &parts[..]
            } else {
                parts.get(1..)?
            };
            (0.0, rest)
        }
        GradientKind::Conic => {
            let tokens = split_tokens(first, Sep::Whitespace, env.2, false)?;
            let keyword = *tokens.first()?;
            let is_from = keyword.eq_ignore_ascii_case("from");
            let rest = if is_from || keyword.eq_ignore_ascii_case("at") {
                parts.get(1..)?
            } else {
                &parts[..]
            };
            let from = if is_from {
                parse_angle_deg(tokens.get(1)?, env.0, env.2)?
            } else {
                0.0
            };
            (from, rest)
        }
    };
    (2..=MAX_GRADIENT_STOPS)
        .contains(&rest.len())
        .then_some(())?;
    let stops: Vec<GradientStop> = rest
        .iter()
        .map(|part| stop(part, env))
        .collect::<Option<_>>()?;
    Some(match kind {
        GradientKind::Linear => BgImage::LinearGradient {
            angle_deg,
            stops,
            repeating,
        },
        GradientKind::Radial => BgImage::RadialGradient { stops, repeating },
        GradientKind::Conic => BgImage::ConicGradient {
            from_deg: angle_deg,
            stops,
            repeating,
        },
    })
}

#[cold]
#[inline(never)]
fn linear_dir(part: &str, env: &Env) -> Option<f32> {
    let s = part.trim_ascii();
    let fixed = [
        ("to top", 0.0),
        ("to right", 90.0),
        ("to bottom", 180.0),
        ("to left", 270.0),
        ("to top right", 45.0),
        ("to right top", 45.0),
        ("to bottom right", 135.0),
        ("to right bottom", 135.0),
        ("to bottom left", 225.0),
        ("to left bottom", 225.0),
        ("to top left", 315.0),
        ("to left top", 315.0),
    ];
    if let Some(&(_, degrees)) = fixed.iter().find(|entry| s.eq_ignore_ascii_case(entry.0)) {
        return Some(degrees);
    }
    parse_angle_deg(s, env.0, env.2)
}

#[cold]
#[inline(never)]
fn stop(part: &str, env: &Env) -> Option<GradientStop> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    (1..=3).contains(&tokens.len()).then_some(())?;
    let parsed = parse_color(tokens[0], env.1);
    let (color, rest) = match parsed {
        Some(ColorValue::Rgba(channels)) => (Some(Rgba8(channels)), &tokens[1..]),
        Some(_) => (None, &tokens[1..]),
        None => (None, &tokens[..]),
    };
    let position = rest.first().and_then(|token| length(token, env));
    (parsed.is_some() || position.is_some()).then_some(GradientStop { color, position })
}

pub fn write_filter_list(filters: &[FilterOp], current: Rgba8) -> String {
    if filters.is_empty() {
        return "none".to_owned();
    }
    let mut out = String::new();
    for (index, op) in filters.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        match op {
            FilterOp::Blur(v) => out.push_str(&format!("blur({}px)", fmt_num(*v))),
            FilterOp::Brightness(v) => out.push_str(&format!("brightness({})", fmt_num(*v))),
            FilterOp::Contrast(v) => out.push_str(&format!("contrast({})", fmt_num(*v))),
            FilterOp::Grayscale(v) => out.push_str(&format!("grayscale({})", fmt_num(*v))),
            FilterOp::HueRotate(v) => out.push_str(&format!("hue-rotate({}deg)", fmt_num(*v))),
            FilterOp::Invert(v) => out.push_str(&format!("invert({})", fmt_num(*v))),
            FilterOp::Opacity(v) => out.push_str(&format!("opacity({})", fmt_num(*v))),
            FilterOp::Saturate(v) => out.push_str(&format!("saturate({})", fmt_num(*v))),
            FilterOp::Sepia(v) => out.push_str(&format!("sepia({})", fmt_num(*v))),
            FilterOp::DropShadow {
                offset_x,
                offset_y,
                blur,
                color,
            } => {
                out.push_str("drop-shadow(");
                push_color(color.unwrap_or(current), &mut out);
                out.push_str(&format!(
                    " {}px {}px {}px)",
                    fmt_num(*offset_x),
                    fmt_num(*offset_y),
                    fmt_num(*blur)
                ));
            }
            FilterOp::Url(url) => out.push_str(&format!(
                "url(\"{}\")",
                url.replace('\\', "\\\\").replace('"', "\\\"")
            )),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filters(input: &str) -> Option<Vec<FilterOp>> {
        parse_filter_list(
            input,
            &EvalContext::default(),
            false,
            &StyleLimits::default(),
        )
    }

    fn images(input: &str) -> Option<Vec<BgImage>> {
        parse_background_images(
            input,
            &EvalContext::default(),
            false,
            &StyleLimits::default(),
        )
    }

    #[test]
    fn parses_filter_list() {
        assert_eq!(filters("none"), Some(vec![]));
        let ops =
            filters("blur(2px) brightness(150%) hue-rotate(90deg) drop-shadow(1px 2px 3px red)")
                .unwrap();
        assert_eq!(ops[0], FilterOp::Blur(2.0));
        assert_eq!(ops[1], FilterOp::Brightness(1.5));
        assert_eq!(ops[2], FilterOp::HueRotate(90.0));
        assert!(matches!(
            ops[3],
            FilterOp::DropShadow {
                offset_x: 1.0,
                offset_y: 2.0,
                blur: 3.0,
                ..
            }
        ));
        assert_eq!(filters("blur(-2px)"), None);
        assert_eq!(filters("brightness(-1)"), None);
        assert_eq!(filters("contrast(-10%)"), None);
        assert_eq!(filters("saturate(-0.5)"), None);
    }

    #[test]
    fn parses_filter_calc_clamps_and_urls() {
        assert_eq!(filters("blur()"), Some(vec![FilterOp::Blur(0.0)]));
        assert_eq!(
            filters("brightness() brightness(300%) brightness(calc(-10))"),
            Some(vec![
                FilterOp::Brightness(1.0),
                FilterOp::Brightness(3.0),
                FilterOp::Brightness(0.0),
            ])
        );
        assert_eq!(
            filters("grayscale(calc(50%)) grayscale(calc(2)) grayscale(calc(-10))"),
            Some(vec![
                FilterOp::Grayscale(0.5),
                FilterOp::Grayscale(1.0),
                FilterOp::Grayscale(0.0),
            ])
        );
        assert_eq!(
            filters("hue-rotate() hue-rotate(calc(90deg))"),
            Some(vec![FilterOp::HueRotate(0.0), FilterOp::HueRotate(90.0)])
        );
        assert_eq!(
            filters("url(#a) blur(2px) url('#b')"),
            Some(vec![
                FilterOp::Url("#a".to_owned()),
                FilterOp::Blur(2.0),
                FilterOp::Url("#b".to_owned()),
            ])
        );
        assert_eq!(
            write_filter_list(
                &[FilterOp::Url("#a".to_owned()), FilterOp::Brightness(0.5)],
                Rgba8::BLACK
            ),
            "url(\"#a\") brightness(0.5)"
        );
    }

    #[test]
    fn parses_gradients() {
        let linear = images("linear-gradient(to right, red, blue)").unwrap();
        assert!(matches!(
            &linear[0],
            BgImage::LinearGradient { angle_deg, stops, .. }
                if (*angle_deg - 90.0).abs() < 1e-3 && stops.len() == 2
        ));
        let radial = images("repeating-radial-gradient(circle at center, red, blue)").unwrap();
        assert!(matches!(
            &radial[0],
            BgImage::RadialGradient {
                repeating: true,
                ..
            }
        ));
        let conic = images("conic-gradient(from 45deg at center, red, blue)").unwrap();
        assert!(matches!(
            &conic[0],
            BgImage::ConicGradient { from_deg, .. } if (*from_deg - 45.0).abs() < 1e-3
        ));
        let layers = images("url(a.png), linear-gradient(0.25turn, red 0%, blue 100%)").unwrap();
        assert_eq!(layers[0], BgImage::Url("a.png".to_string()));
        assert!(matches!(
            &layers[1],
            BgImage::LinearGradient { angle_deg, .. } if (*angle_deg - 90.0).abs() < 1e-3
        ));
    }

    #[test]
    fn rejects_too_many_stops() {
        let stops = ["red"; MAX_GRADIENT_STOPS + 1].join(", ");
        assert_eq!(images(&format!("linear-gradient({stops})")), None);
    }
}
