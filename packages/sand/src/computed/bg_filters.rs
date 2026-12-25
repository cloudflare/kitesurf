// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parsers for CSS filter lists, background images, and clip-path values.

use smallvec::SmallVec;

use crate::computed::types::{LengthPct, Rgba8};
use crate::computed::StylePool;
use crate::limits::StyleLimits;
use crate::values::calc::{
    CalcLength, EvalContext, ResolvedLengthPct, parse_length_or_pct, parse_length_or_pct_tree,
    strip_prefix_ci, strip_suffix_ci,
};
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
    for token in split(trimmed, &env, Sep::Whitespace)? {
        ops.push(filter_token(token, &env)?);
    }
    Some(ops)
}

#[cold]
#[inline(never)]
fn filter_token(token: &str, env: &Env) -> Option<FilterOp> {
    let (name, args) = function(token)?;
    let op = if name.eq_ignore_ascii_case("blur") {
        FilterOp::Blur(px(one(args, env)?, env).filter(|v| *v >= 0.0)?)
    } else if name.eq_ignore_ascii_case("brightness") {
        FilterOp::Brightness(amount(args, env)?)
    } else if name.eq_ignore_ascii_case("contrast") {
        FilterOp::Contrast(amount(args, env)?)
    } else if name.eq_ignore_ascii_case("saturate") {
        FilterOp::Saturate(amount(args, env)?)
    } else if name.eq_ignore_ascii_case("grayscale") {
        FilterOp::Grayscale(amount(args, env)?.min(1.0))
    } else if name.eq_ignore_ascii_case("invert") {
        FilterOp::Invert(amount(args, env)?.min(1.0))
    } else if name.eq_ignore_ascii_case("opacity") {
        FilterOp::Opacity(amount(args, env)?.min(1.0))
    } else if name.eq_ignore_ascii_case("sepia") {
        FilterOp::Sepia(amount(args, env)?.min(1.0))
    } else if name.eq_ignore_ascii_case("hue-rotate") {
        FilterOp::HueRotate(angle(one(args, env)?)?)
    } else if name.eq_ignore_ascii_case("drop-shadow") {
        drop_shadow(args, env)?
    } else {
        return None;
    };
    Some(op)
}

#[cold]
#[inline(never)]
fn drop_shadow(args: &str, env: &Env) -> Option<FilterOp> {
    let mut lengths = SmallVec::<[f32; 3]>::new();
    let mut color = None;
    for token in split(args, env, Sep::Whitespace)? {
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
    let tokens = split(args, env, Sep::Whitespace)?;
    match tokens.as_slice() {
        [only] => Some(*only),
        _ => None,
    }
}

fn amount(args: &str, env: &Env) -> Option<f32> {
    let s = one(args, env)?;
    let (number, scale) = s.strip_suffix('%').map_or((s, 1.0), |n| (n, 0.01));
    let value = number.trim_ascii().parse::<f32>().ok()? * scale;
    (value.is_finite() && value >= 0.0).then_some(value)
}

fn angle(token: &str) -> Option<f32> {
    let s = token.trim_ascii();
    let pair = strip_suffix_ci(s, "deg")
        .map(|n| (n, 1.0))
        .or_else(|| strip_suffix_ci(s, "grad").map(|n| (n, 0.9)))
        .or_else(|| strip_suffix_ci(s, "rad").map(|n| (n, 57.295_78)))
        .or_else(|| strip_suffix_ci(s, "turn").map(|n| (n, 360.0)))
        .or_else(|| (s == "0" || s == "-0").then_some((s, 1.0)))?;
    let value = pair.0.trim_ascii().parse::<f32>().ok()? * pair.1;
    value.is_finite().then_some(value)
}

fn px(token: &str, env: &Env) -> Option<f32> {
    match length(token, env)? {
        LengthPct::Px(value) if value.is_finite() => Some(value),
        _ => None,
    }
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
    for layer in split(trimmed, &env, Sep::Comma)? {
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

fn parse_url(token: &str) -> Option<String> {
    let s = token.trim_ascii();
    s.get(..4)?.eq_ignore_ascii_case("url(").then_some(())?;
    let inner = s.get(4..)?.strip_suffix(')')?.trim_ascii();
    let quoted = ['"', '\'']
        .into_iter()
        .find_map(|quote| inner.strip_prefix(quote)?.strip_suffix(quote));
    Some(quoted.unwrap_or(inner).to_string())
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
    let parts = split(args, env, Sep::Comma)?;
    let first = *parts.first()?;
    let (angle_deg, rest) = match kind {
        GradientKind::Linear => match linear_dir(first) {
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
            let tokens = split(first, env, Sep::Whitespace)?;
            let keyword = *tokens.first()?;
            let is_from = keyword.eq_ignore_ascii_case("from");
            let rest = if is_from || keyword.eq_ignore_ascii_case("at") {
                parts.get(1..)?
            } else {
                &parts[..]
            };
            let from = if is_from { angle(tokens.get(1)?)? } else { 0.0 };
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
fn linear_dir(part: &str) -> Option<f32> {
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
    angle(s)
}

#[cold]
#[inline(never)]
fn stop(part: &str, env: &Env) -> Option<GradientStop> {
    let tokens = split(part, env, Sep::Whitespace)?;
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

fn clip_radius(token: &str, env: &Env, pool: &mut StylePool) -> Option<LengthPct> {
    if let Some(CalcLength::Expr(node)) = parse_length_or_pct_tree(token, env.0, env.2) {
        return Some(LengthPct::Expr(pool.intern_calc_expr(node.non_negative())));
    }
    clip_length(token, env, pool)
}

fn clip_length(token: &str, env: &Env, pool: &mut StylePool) -> Option<LengthPct> {
    let s = token.trim_ascii();
    if s == "0" || s == "-0" {
        return Some(LengthPct::Px(0.0));
    }
    Some(match parse_length_or_pct_tree(s, env.0, env.2)? {
        CalcLength::Px(px) => LengthPct::Px(px),
        CalcLength::Pct(pct) => LengthPct::Pct(pct),
        CalcLength::Calc { px, pct } => LengthPct::Calc { px, pct },
        CalcLength::Expr(node) => LengthPct::Expr(pool.intern_calc_expr(node)),
    })
}

#[cold]
#[inline(never)]
pub fn parse_clip_path(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<ClipPathSpec> {
    let trimmed = input.trim_ascii();
    if trimmed.eq_ignore_ascii_case("none") {
        return Some(ClipPathSpec::None);
    }
    let (name, args) = function(trimmed)?;
    let env = Env(ctx, false, limits);
    if name.eq_ignore_ascii_case("inset") {
        inset(args, &env, pool)
    } else if name.eq_ignore_ascii_case("rect") {
        rect(args, &env, pool)
    } else if name.eq_ignore_ascii_case("circle") {
        circle(args, &env, pool)
    } else if name.eq_ignore_ascii_case("ellipse") {
        ellipse(args, &env, pool)
    } else if name.eq_ignore_ascii_case("polygon") {
        polygon(args, &env, pool)
    } else {
        None
    }
}

#[cold]
#[inline(never)]
fn inset(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    let tokens = split(args, env, Sep::Whitespace)?;
    let round = tokens
        .iter()
        .position(|token| token.eq_ignore_ascii_case("round"));
    let parsed: Vec<LengthPct> = tokens[..round.unwrap_or(tokens.len())]
        .iter()
        .map(|token| clip_length(token, env, pool))
        .collect::<Option<_>>()?;
    let edges = match parsed.as_slice() {
        [a] => [*a; 4],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    };
    let radius = match round {
        Some(index) => Some(clip_radius(tokens.get(index + 1)?, env, pool)?),
        None => None,
    };
    Some(ClipPathSpec::Inset { edges, radius })
}

#[cold]
#[inline(never)]
fn rect(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    let tokens = split(args, env, Sep::Whitespace)?;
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
    let ClipPathSpec::Inset { edges, radius } = inset(&normalized.join(" "), env, pool)? else {
        return None;
    };
    Some(ClipPathSpec::Rect { edges, radius })
}

#[cold]
#[inline(never)]
fn circle(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    let mut radii = shape_radii(args, env, pool)?.into_iter();
    let radius = radii.next().flatten();
    radii
        .next()
        .is_none()
        .then_some(ClipPathSpec::Circle { radius })
}

#[cold]
#[inline(never)]
fn ellipse(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    let mut radii = shape_radii(args, env, pool)?.into_iter();
    let rx = radii.next().flatten();
    let ry = radii.next().flatten();
    radii
        .next()
        .is_none()
        .then_some(ClipPathSpec::Ellipse { rx, ry })
}

#[cold]
#[inline(never)]
fn shape_radii(args: &str, env: &Env, pool: &mut StylePool) -> Option<Vec<Option<LengthPct>>> {
    let tokens = split(args, env, Sep::Whitespace)?;
    let mut radii = Vec::new();
    for token in tokens
        .iter()
        .take_while(|token| !token.eq_ignore_ascii_case("at"))
    {
        let extent = strip_prefix_ci(token, "closest-").is_some()
            || strip_prefix_ci(token, "farthest-").is_some();
        radii.push(if extent {
            None
        } else {
            Some(clip_radius(token, env, pool)?)
        });
    }
    Some(radii)
}

#[cold]
#[inline(never)]
fn polygon(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    let parts = split(args, env, Sep::Comma)?;
    let first = parts.first()?.trim_ascii();
    let skip =
        usize::from(first.eq_ignore_ascii_case("nonzero") || first.eq_ignore_ascii_case("evenodd"));
    let mut points = Vec::new();
    for part in &parts[skip..] {
        let tokens = split(part, env, Sep::Whitespace)?;
        (tokens.len() == 2).then_some(())?;
        points.push((
            clip_length(tokens[0], env, pool)?,
            clip_length(tokens[1], env, pool)?,
        ));
    }
    (!points.is_empty()).then_some(ClipPathSpec::Polygon { points })
}

fn function(token: &str) -> Option<(&str, &str)> {
    let open = token.find('(')?;
    let name = token.get(..open)?.trim_ascii();
    let args = token.get(open + 1..)?.strip_suffix(')')?;
    (!name.is_empty()).then_some((name, args))
}

#[derive(Clone, Copy)]
enum Sep {
    Comma,
    Whitespace,
}

impl Sep {
    fn hit(self, byte: u8) -> bool {
        match self {
            Sep::Comma => byte == b',',
            Sep::Whitespace => byte.is_ascii_whitespace(),
        }
    }
}

// ASCII byte scan; only ASCII delimiters and parens split or nest, so this
// matches the char-based walk on every UTF-8 input while avoiding per-char work.
fn split<'a>(input: &'a str, env: &Env, sep: Sep) -> Option<SmallVec<[&'a str; 4]>> {
    let (mut out, mut depth, mut start) = (SmallVec::new(), 0usize, None);
    let max_depth = usize::from(env.2.max_nesting_depth);
    for (index, byte) in input.bytes().enumerate() {
        depth = match byte {
            b'(' => depth + 1,
            b')' => depth.checked_sub(1)?,
            _ => depth,
        };
        if depth > max_depth {
            return None;
        }
        if depth == 0 && sep.hit(byte) {
            out.extend(start.take().and_then(|begin| input.get(begin..index)));
            continue;
        }
        start.get_or_insert(index);
    }
    if depth != 0 {
        return None;
    }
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
        let mut pool = StylePool::new();
        parse_clip_path(
            input,
            &EvalContext::default(),
            &StyleLimits::default(),
            &mut pool,
        )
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

    #[test]
    fn parses_clip_path_math_expressions() {
        let mut pool = StylePool::new();
        let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
        let input = "polygon(0 0, 0 100%, 100% 100%, 100% 0, min(100%, 50% + 1em / 2) 0, 50% calc(-1 * .5em), max(0%, 50% - 1em / 2) 0)";
        let Some(ClipPathSpec::Polygon { points }) =
            parse_clip_path(input, &ctx, &limits, &mut pool)
        else {
            panic!("polygon expression should parse");
        };
        assert_eq!(points.len(), 7);
        let LengthPct::Expr(id) = points[4].0 else {
            panic!("min should be an expression");
        };
        assert!((pool.resolve_calc_expr(id, 100.0) - 58.0).abs() < 1e-3);
        assert_eq!(points[5].1, LengthPct::Px(-8.0));
        let LengthPct::Expr(id) = points[6].0 else {
            panic!("max should be an expression");
        };
        assert!((pool.resolve_calc_expr(id, 100.0) - 42.0).abs() < 1e-3);
        assert!(matches!(
            parse_clip_path("circle(min(10px, 50%))", &ctx, &limits, &mut pool),
            Some(ClipPathSpec::Circle {
                radius: Some(LengthPct::Expr(_))
            })
        ));
        assert!(matches!(
            parse_clip_path(
                "ellipse(min(10px, 50%) max(10px, 50%))",
                &ctx,
                &limits,
                &mut pool
            ),
            Some(ClipPathSpec::Ellipse {
                rx: Some(LengthPct::Expr(_)),
                ry: Some(LengthPct::Expr(_))
            })
        ));
        assert!(matches!(
            parse_clip_path(
                "inset(min(10px, 50%) 0 round max(10px, 5%))",
                &ctx,
                &limits,
                &mut pool
            ),
            Some(ClipPathSpec::Inset {
                edges: [LengthPct::Expr(_), LengthPct::Px(0.0), _, _],
                radius: Some(LengthPct::Expr(_))
            })
        ));
        let negative = "circle(min(10px, 50% - 100px))";
        let Some(ClipPathSpec::Circle {
            radius: Some(LengthPct::Expr(id)),
        }) = parse_clip_path(negative, &ctx, &limits, &mut pool)
        else {
            panic!("mixed radius should be an expression");
        };
        assert_eq!(pool.resolve_calc_expr(id, 100.0), 0.0);
        assert!(parse_clip_path("circle(min(10px, 5))", &ctx, &limits, &mut pool).is_none());
    }
}
