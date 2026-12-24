// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parsers for CSS filter lists, background images, and clip-path values.

use crate::computed::types::{LengthPct, Rgba8};
use crate::limits::StyleLimits;
use crate::values::calc::{EvalContext, ResolvedLengthPct, parse_length_or_pct};
use crate::values::color::{ColorValue, parse_color};

const MAX_GRADIENT_STOPS: usize = 256;

struct Env<'a>(&'a EvalContext, bool, &'a StyleLimits);

#[derive(Clone, Copy, Debug, PartialEq)]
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

#[derive(Clone, Debug, PartialEq)]
pub enum ClipPathSpec {
    None,
    Inset {
        edges: [LengthPct; 4],
        radius: Option<LengthPct>,
    },
    Rect {
        edges: [LengthPct; 4],
        radius: Option<LengthPct>,
    },
    Circle {
        radius: Option<LengthPct>,
    },
    Ellipse {
        rx: Option<LengthPct>,
        ry: Option<LengthPct>,
    },
    Polygon {
        points: Vec<(LengthPct, LengthPct)>,
    },
}

pub fn parse_filter_list(
    input: &str,
    ctx: &EvalContext,
    dark_mode: bool,
    limits: &StyleLimits,
) -> Option<Vec<FilterOp>> {
    let trimmed = input.trim();
    (!trimmed.is_empty()).then_some(())?;
    if trimmed.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let env = Env(ctx, dark_mode, limits);
    let mut ops = Vec::new();
    for token in split(trimmed, &env, char::is_whitespace)? {
        ops.push(filter_token(token, &env)?);
    }
    Some(ops)
}

fn filter_token(token: &str, env: &Env) -> Option<FilterOp> {
    let (name, args) = function(token)?;
    let op = match name.to_ascii_lowercase().as_str() {
        "blur" => FilterOp::Blur(px(one(args, env)?, env).filter(|v| *v >= 0.0)?),
        "brightness" => FilterOp::Brightness(amount(args, env)?),
        "contrast" => FilterOp::Contrast(amount(args, env)?),
        "saturate" => FilterOp::Saturate(amount(args, env)?),
        "grayscale" => FilterOp::Grayscale(amount(args, env)?.min(1.0)),
        "invert" => FilterOp::Invert(amount(args, env)?.min(1.0)),
        "opacity" => FilterOp::Opacity(amount(args, env)?.min(1.0)),
        "sepia" => FilterOp::Sepia(amount(args, env)?.min(1.0)),
        "hue-rotate" => FilterOp::HueRotate(angle(one(args, env)?)?),
        "drop-shadow" => drop_shadow(args, env)?,
        _ => return None,
    };
    Some(op)
}

fn drop_shadow(args: &str, env: &Env) -> Option<FilterOp> {
    let mut lengths = Vec::new();
    let mut color = None;
    for token in split(args, env, char::is_whitespace)? {
        match parse_color(token, env.1) {
            Some(ColorValue::Rgba(channels)) => color = Some(Rgba8(channels)),
            Some(_) => color = None,
            None => lengths.push(px(token, env)?),
        }
    }
    let blur = lengths.get(2).copied().unwrap_or(0.0);
    ((2..=3).contains(&lengths.len()) && blur >= 0.0).then_some(())?;
    Some(FilterOp::DropShadow {
        offset_x: lengths[0],
        offset_y: lengths[1],
        blur,
        color,
    })
}

fn one<'a>(args: &'a str, env: &Env) -> Option<&'a str> {
    let tokens = split(args, env, char::is_whitespace)?;
    match tokens.as_slice() {
        [only] => Some(*only),
        _ => None,
    }
}

fn amount(args: &str, env: &Env) -> Option<f32> {
    let s = one(args, env)?;
    let (number, scale) = s.strip_suffix('%').map_or((s, 1.0), |n| (n, 0.01));
    let value = number.trim().parse::<f32>().ok()? * scale;
    (value.is_finite() && value >= 0.0).then_some(value)
}

fn angle(token: &str) -> Option<f32> {
    let s = token.trim().to_ascii_lowercase();
    let pair = s
        .strip_suffix("deg")
        .map(|n| (n, 1.0))
        .or_else(|| s.strip_suffix("grad").map(|n| (n, 0.9)))
        .or_else(|| s.strip_suffix("rad").map(|n| (n, 57.295_78)))
        .or_else(|| s.strip_suffix("turn").map(|n| (n, 360.0)))
        .or_else(|| (s == "0" || s == "-0").then_some((s.as_str(), 1.0)))?;
    let value = pair.0.trim().parse::<f32>().ok()? * pair.1;
    value.is_finite().then_some(value)
}

fn px(token: &str, env: &Env) -> Option<f32> {
    match length(token, env)? {
        LengthPct::Px(value) if value.is_finite() => Some(value),
        _ => None,
    }
}

fn length(token: &str, env: &Env) -> Option<LengthPct> {
    let s = token.trim();
    if s == "0" || s == "-0" {
        return Some(LengthPct::Px(0.0));
    }
    Some(match parse_length_or_pct(s, env.0, env.2)? {
        ResolvedLengthPct::Px(px) => LengthPct::Px(px),
        ResolvedLengthPct::Pct(pct) => LengthPct::Pct(pct),
        ResolvedLengthPct::Calc { px, pct } => LengthPct::Calc { px, pct },
    })
}

pub fn parse_background_images(
    input: &str,
    ctx: &EvalContext,
    dark_mode: bool,
    limits: &StyleLimits,
) -> Option<Vec<BgImage>> {
    let trimmed = input.trim();
    (!trimmed.is_empty()).then_some(())?;
    let env = Env(ctx, dark_mode, limits);
    let mut images = Vec::new();
    for layer in split(trimmed, &env, |ch| ch == ',')? {
        images.push(bg_layer(layer, &env)?);
    }
    Some(images)
}

fn bg_layer(layer: &str, env: &Env) -> Option<BgImage> {
    let s = layer.trim();
    if s.eq_ignore_ascii_case("none") {
        return Some(BgImage::None);
    }
    if let Some(url) = parse_url(s) {
        return Some(BgImage::Url(url));
    }
    let (name, args) = function(s)?;
    let lower = name.to_ascii_lowercase();
    let (repeating, base) = match lower.strip_prefix("repeating-") {
        Some(rest) => (true, rest),
        None => (false, lower.as_str()),
    };
    gradient(base, args, repeating, env)
}

fn parse_url(token: &str) -> Option<String> {
    let s = token.trim();
    s.get(..4)?.eq_ignore_ascii_case("url(").then_some(())?;
    let inner = s.get(4..)?.strip_suffix(')')?.trim();
    let quoted = ['"', '\'']
        .into_iter()
        .find_map(|quote| inner.strip_prefix(quote)?.strip_suffix(quote));
    Some(quoted.unwrap_or(inner).to_string())
}

fn gradient(kind: &str, args: &str, repeating: bool, env: &Env) -> Option<BgImage> {
    let parts = split(args, env, |ch| ch == ',')?;
    let first = *parts.first()?;
    let (angle_deg, rest) = match kind {
        "linear-gradient" => match linear_dir(first) {
            Some(value) => (value, parts.get(1..)?),
            None => (180.0, &parts[..]),
        },
        "radial-gradient" => {
            let rest = if stop(first, env).is_some() {
                &parts[..]
            } else {
                parts.get(1..)?
            };
            (0.0, rest)
        }
        "conic-gradient" => {
            let tokens = split(first, env, char::is_whitespace)?;
            let keyword = tokens.first()?.to_ascii_lowercase();
            let rest = if keyword == "from" || keyword == "at" {
                parts.get(1..)?
            } else {
                &parts[..]
            };
            let from = if keyword == "from" {
                angle(tokens.get(1)?)?
            } else {
                0.0
            };
            (from, rest)
        }
        _ => return None,
    };
    (2..=MAX_GRADIENT_STOPS)
        .contains(&rest.len())
        .then_some(())?;
    let stops: Vec<GradientStop> = rest
        .iter()
        .map(|part| stop(part, env))
        .collect::<Option<_>>()?;
    Some(match kind {
        "linear-gradient" => BgImage::LinearGradient {
            angle_deg,
            stops,
            repeating,
        },
        "radial-gradient" => BgImage::RadialGradient { stops, repeating },
        _ => BgImage::ConicGradient {
            from_deg: angle_deg,
            stops,
            repeating,
        },
    })
}

fn linear_dir(part: &str) -> Option<f32> {
    let lower = part.trim().to_ascii_lowercase();
    let fixed = match lower.as_str() {
        "to top" => 0.0,
        "to right" => 90.0,
        "to bottom" => 180.0,
        "to left" => 270.0,
        "to top right" | "to right top" => 45.0,
        "to bottom right" | "to right bottom" => 135.0,
        "to bottom left" | "to left bottom" => 225.0,
        "to top left" | "to left top" => 315.0,
        _ => return angle(&lower),
    };
    Some(fixed)
}

fn stop(part: &str, env: &Env) -> Option<GradientStop> {
    let tokens = split(part, env, char::is_whitespace)?;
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

pub fn parse_clip_path(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<ClipPathSpec> {
    let trimmed = input.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return Some(ClipPathSpec::None);
    }
    let (name, args) = function(trimmed)?;
    let env = Env(ctx, false, limits);
    match name.to_ascii_lowercase().as_str() {
        "inset" => inset(args, &env),
        "rect" => rect(args, &env),
        "circle" => circle(args, &env),
        "ellipse" => ellipse(args, &env),
        "polygon" => polygon(args, &env),
        _ => None,
    }
}

fn inset(args: &str, env: &Env) -> Option<ClipPathSpec> {
    let tokens = split(args, env, char::is_whitespace)?;
    let round = tokens
        .iter()
        .position(|token| token.eq_ignore_ascii_case("round"));
    let parsed: Vec<LengthPct> = tokens[..round.unwrap_or(tokens.len())]
        .iter()
        .map(|token| length(token, env))
        .collect::<Option<_>>()?;
    let edges = match parsed.as_slice() {
        [a] => [*a; 4],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    };
    let radius = match round {
        Some(index) => Some(length(tokens.get(index + 1)?, env)?),
        None => None,
    };
    Some(ClipPathSpec::Inset { edges, radius })
}

fn rect(args: &str, env: &Env) -> Option<ClipPathSpec> {
    let tokens = split(args, env, char::is_whitespace)?;
    let normalized: Vec<&str> = tokens
        .iter()
        .map(|token| {
            if token.eq_ignore_ascii_case("auto") {
                "0"
            } else {
                *token
            }
        })
        .collect();
    let ClipPathSpec::Inset { edges, radius } = inset(&normalized.join(" "), env)? else {
        return None;
    };
    Some(ClipPathSpec::Rect { edges, radius })
}

fn circle(args: &str, env: &Env) -> Option<ClipPathSpec> {
    let mut radii = shape_radii(args, env)?.into_iter();
    let radius = radii.next().flatten();
    radii
        .next()
        .is_none()
        .then_some(ClipPathSpec::Circle { radius })
}

fn ellipse(args: &str, env: &Env) -> Option<ClipPathSpec> {
    let mut radii = shape_radii(args, env)?.into_iter();
    let rx = radii.next().flatten();
    let ry = radii.next().flatten();
    radii
        .next()
        .is_none()
        .then_some(ClipPathSpec::Ellipse { rx, ry })
}

fn shape_radii(args: &str, env: &Env) -> Option<Vec<Option<LengthPct>>> {
    let tokens = split(args, env, char::is_whitespace)?;
    let mut radii = Vec::new();
    for token in tokens
        .iter()
        .take_while(|token| !token.eq_ignore_ascii_case("at"))
    {
        let lower = token.to_ascii_lowercase();
        let extent = lower.starts_with("closest-") || lower.starts_with("farthest-");
        radii.push(if extent {
            None
        } else {
            Some(length(token, env)?)
        });
    }
    Some(radii)
}

fn polygon(args: &str, env: &Env) -> Option<ClipPathSpec> {
    let parts = split(args, env, |ch| ch == ',')?;
    let first = parts.first()?.trim();
    let skip =
        usize::from(first.eq_ignore_ascii_case("nonzero") || first.eq_ignore_ascii_case("evenodd"));
    let mut points = Vec::new();
    for part in &parts[skip..] {
        let tokens = split(part, env, char::is_whitespace)?;
        (tokens.len() == 2).then_some(())?;
        points.push((length(tokens[0], env)?, length(tokens[1], env)?));
    }
    (!points.is_empty()).then_some(ClipPathSpec::Polygon { points })
}

fn function(token: &str) -> Option<(&str, &str)> {
    let open = token.find('(')?;
    let name = token.get(..open)?.trim();
    let args = token.get(open + 1..)?.strip_suffix(')')?;
    (!name.is_empty()).then_some((name, args))
}

fn split<'a>(input: &'a str, env: &Env, sep: fn(char) -> bool) -> Option<Vec<&'a str>> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0usize, None);
    for (index, ch) in input.char_indices() {
        depth = match ch {
            '(' => depth + 1,
            ')' => depth.checked_sub(1)?,
            _ => depth,
        };
        (depth <= usize::from(env.2.max_nesting_depth)).then_some(())?;
        let cut = depth == 0 && sep(ch);
        if cut {
            out.extend(start.take().and_then(|begin| input.get(begin..index)));
            continue;
        }
        start.get_or_insert(index);
    }
    (depth == 0).then_some(())?;
    out.extend(start.and_then(|begin| input.get(begin..)));
    (out.len() <= env.2.max_tokens).then_some(out)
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

    fn clip(input: &str) -> Option<ClipPathSpec> {
        parse_clip_path(input, &EvalContext::default(), &StyleLimits::default())
    }

    #[test]
    fn parses_filter_list() {
        assert_eq!(filters("none"), Some(vec![]));
        let ops =
            filters("blur(2px) brightness(150%) hue-rotate(90deg) drop-shadow(1px 2px 3px red)");
        let ops = ops.unwrap();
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

    #[test]
    fn parses_clip_path_shapes() {
        assert_eq!(clip("none"), Some(ClipPathSpec::None));
        let inset = clip("inset(10px 20% 30px 40% round 5px)").unwrap();
        assert!(matches!(
            inset,
            ClipPathSpec::Inset { edges, radius: Some(LengthPct::Px(5.0)) }
                if edges[0] == LengthPct::Px(10.0) && edges[1] == LengthPct::Pct(20.0)
                    && edges[2] == LengthPct::Px(30.0) && edges[3] == LengthPct::Pct(40.0)
        ));
        assert!(matches!(
            clip("circle(50%)"),
            Some(ClipPathSpec::Circle {
                radius: Some(LengthPct::Pct(50.0))
            })
        ));
        let polygon = clip("polygon(0 0, 100% 0, 100% 100%)").unwrap();
        assert!(matches!(polygon, ClipPathSpec::Polygon { points } if points.len() == 3));
        assert!(matches!(
            clip("rect(0 0 0 0)"),
            Some(ClipPathSpec::Rect {
                edges: [
                    LengthPct::Px(0.0),
                    LengthPct::Px(0.0),
                    LengthPct::Px(0.0),
                    LengthPct::Px(0.0)
                ],
                radius: None
            })
        ));
        assert!(matches!(
            clip("polygon(50% 0, 100% 50%, 50% 100%)"),
            Some(ClipPathSpec::Polygon { points }) if points.len() == 3
                && points[0] == (LengthPct::Pct(50.0), LengthPct::Px(0.0))
        ));
    }
}
