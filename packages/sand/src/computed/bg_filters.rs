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
use crate::values::color::{
    parse_color, parse_specified_color, Color, ColorSpace, ColorValue, SpecifiedColor,
};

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
pub enum StopPos {
    Lp(LengthPct),
    Angle(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientStop {
    Stop {
        color: Option<Color>,
        position: Option<StopPos>,
    },
    Hint(StopPos),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SideDir {
    Top,
    Right,
    Bottom,
    Left,
    RightTop,
    RightBottom,
    LeftBottom,
    LeftTop,
}

impl SideDir {
    fn name(self) -> &'static str {
        match self {
            Self::Top => "to top",
            Self::Right => "to right",
            Self::Bottom => "to bottom",
            Self::Left => "to left",
            Self::RightTop => "to right top",
            Self::RightBottom => "to right bottom",
            Self::LeftBottom => "to left bottom",
            Self::LeftTop => "to left top",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineDir {
    Angle(f32),
    Side(SideDir),
}

impl LineDir {
    pub fn is_default(self) -> bool {
        matches!(self, Self::Angle(angle) if angle == 180.0) || self == Self::Side(SideDir::Bottom)
    }
    pub fn write(self, out: &mut String) {
        match self {
            Self::Angle(angle) => {
                out.push_str(&fmt_num(angle));
                out.push_str("deg");
            }
            Self::Side(side) => out.push_str(side.name()),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HueMethod {
    Shorter,
    Longer,
    Increasing,
    Decreasing,
    Specified,
}

const HUE_NAMES: &str = "shorter longer increasing decreasing specified";

impl HueMethod {
    fn parse(s: &str) -> Option<Self> {
        let index = HUE_NAMES
            .split_ascii_whitespace()
            .position(|name| s.eq_ignore_ascii_case(name))?;
        Some(
            [
                Self::Shorter,
                Self::Longer,
                Self::Increasing,
                Self::Decreasing,
                Self::Specified,
            ][index],
        )
    }
    fn name(self) -> &'static str {
        HUE_NAMES
            .split_ascii_whitespace()
            .nth(self as usize)
            .unwrap_or("")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InterpMethod {
    pub space: ColorSpace,
    pub hue: HueMethod,
}

impl InterpMethod {
    pub fn default_for(stops: &[GradientStop]) -> Self {
        let modern = stops.iter().any(|stop| match stop {
            GradientStop::Stop {
                color: Some(color), ..
            } => !color.is_legacy_syntax(),
            _ => false,
        });
        let space = if modern {
            ColorSpace::Oklab
        } else {
            ColorSpace::Srgb
        };
        Self {
            space,
            hue: HueMethod::Shorter,
        }
    }
    pub fn write(&self, out: &mut String) {
        out.push_str("in ");
        out.push_str(self.space.name());
        if self.hue != HueMethod::Shorter {
            out.push(' ');
            out.push_str(self.hue.name());
            out.push_str(" hue");
        }
    }
}

pub(crate) fn write_stop_color(color: Option<Color>, current: Option<Rgba8>, out: &mut String) {
    match color.or_else(|| current.map(rgba_to_color)) {
        Some(color) => color.write(out),
        None => out.push_str("currentcolor"),
    }
}

fn rgba_to_color(color: Rgba8) -> Color {
    let [r, g, b, a] = color.0;
    Color::srgb_legacy(r, g, b, f32::from(a) / 255.0)
}

#[derive(Clone, Debug, PartialEq)]
pub enum BgImage {
    None,
    Url(String),
    Raw(String),
    LinearGradient {
        dir: LineDir,
        stops: Vec<GradientStop>,
        repeating: bool,
        interp: InterpMethod,
    },
    RadialGradient {
        prelude: String,
        stops: Vec<GradientStop>,
        repeating: bool,
        interp: InterpMethod,
    },
    ConicGradient {
        from_deg: f32,
        pos: String,
        stops: Vec<GradientStop>,
        repeating: bool,
        interp: InterpMethod,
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
    if name.eq_ignore_ascii_case("paint") {
        let first = args.split(',').next()?.trim_ascii();
        if !first.is_empty()
            && first
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && !first.as_bytes()[0].is_ascii_digit()
        {
            return Some(BgImage::Raw(format!("paint({})", args.trim_ascii())));
        }
        return None;
    }
    if name.eq_ignore_ascii_case("light-dark") {
        let parts = split_tokens(args, Sep::Comma, env.2, false)?;
        if parts.len() != 2 {
            return None;
        }
        let a = bg_layer(parts[0], env)?;
        let _b = bg_layer(parts[1], env)?;
        return Some(if env.1 { _b } else { a });
    }
    if name.eq_ignore_ascii_case("image-set") || name.eq_ignore_ascii_case("-webkit-image-set") {
        return parse_image_set(args, env);
    }
    if name.eq_ignore_ascii_case("image") {
        return parse_image_fn(args, env);
    }
    let (repeating, base) = match strip_prefix_ci(name, "repeating-") {
        Some(rest) => (true, rest),
        None => (false, name),
    };
    gradient(base, args, repeating, env)
}

fn has_res_unit(s: &str) -> bool {
    s.contains("dppx")
        || s.contains("dpi")
        || s.contains("dpcm")
        || s.as_bytes()
            .windows(2)
            .any(|w| w[0].is_ascii_digit() && w[1] == b'x')
}

fn is_calc_resolution(inner: &str) -> bool {
    if !has_res_unit(inner) {
        return false;
    }
    let b = inner.as_bytes();
    let (mut depth, mut start) = (0usize, 0usize);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'+' | b'-'
                if depth == 0
                    && i > 0
                    && i + 1 < b.len()
                    && b[i - 1] == b' '
                    && b[i + 1] == b' ' =>
            {
                let p = inner[start..i].trim_ascii();
                if !p.is_empty() && !has_res_unit(p) {
                    return false;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = inner[start..].trim_ascii();
    tail.is_empty() || has_res_unit(tail)
}

fn is_resolution(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    if let Some(inner) = low.strip_prefix("calc(").and_then(|s| s.strip_suffix(')')) {
        return is_calc_resolution(inner);
    }
    for suf in ["dppx", "dpi", "dpcm", "x"] {
        if let Some(num) = low.strip_suffix(suf) {
            if let Ok(v) = num.parse::<f32>() {
                return v.is_finite() && v >= 0.0;
            }
        }
    }
    false
}

fn is_single_quoted_str(tok: &str) -> bool {
    let b = tok.as_bytes();
    if b.len() < 2 || (b[0] != b'"' && b[0] != b'\'') || b[b.len() - 1] != b[0] {
        return false;
    }
    let q = b[0];
    let mut i = 1;
    while i + 1 < b.len() {
        if b[i] == b'\\' && i + 2 < b.len() {
            i += 2;
            continue;
        }
        if b[i] == q {
            return false;
        }
        i += 1;
    }
    true
}

fn is_image_set_item_image(tok: &str, env: &Env) -> bool {
    if is_single_quoted_str(tok) || parse_url(tok).is_some() {
        return true;
    }
    if tok.eq_ignore_ascii_case("none") {
        return false;
    }
    if let Some((n, _)) = function(tok) {
        if n.eq_ignore_ascii_case("image-set") || n.eq_ignore_ascii_case("-webkit-image-set") {
            return false;
        }
    }
    bg_layer(tok, env).is_some()
}

fn parse_image_set(args: &str, env: &Env) -> Option<BgImage> {
    let items = split_tokens(args, Sep::Comma, env.2, false)?;
    if items.is_empty() {
        return None;
    }
    let mut out_items = Vec::with_capacity(items.len());
    for item in items {
        let toks = split_tokens(item, Sep::Whitespace, env.2, false)?;
        if toks.is_empty() || toks.len() > 3 || !is_image_set_item_image(toks[0], env) {
            return None;
        }
        let mut parts_out = Vec::with_capacity(toks.len());
        if is_single_quoted_str(toks[0]) {
            parts_out.push(format!("url({})", toks[0]));
        } else {
            parts_out.push(toks[0].to_owned());
        }
        let (mut has_res, mut has_type) = (false, false);
        for &tok in &toks[1..] {
            if !has_res && is_resolution(tok) {
                has_res = true;
                parts_out.push(canon_resolution(tok));
            } else if !has_type
                && function(tok).is_some_and(|(n, a)| {
                    n.eq_ignore_ascii_case("type") && is_single_quoted_str(a.trim_ascii())
                })
            {
                has_type = true;
                parts_out.push(tok.to_owned());
            } else {
                return None;
            }
        }
        out_items.push(parts_out.join(" "));
    }
    Some(BgImage::Raw(format!("image-set({})", out_items.join(", "))))
}

fn canon_resolution(tok: &str) -> String {
    let lower = tok.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix('x').filter(|_| !lower.ends_with("dppx")) {
        return format!("{num}dppx");
    }
    tok.to_owned()
}

fn parse_image_fn(args: &str, env: &Env) -> Option<BgImage> {
    let parts = split_tokens(args, Sep::Comma, env.2, false)?;
    if parts.is_empty() {
        return None;
    }
    for (idx, part) in parts.iter().enumerate() {
        let trimmed = part.trim_ascii();
        let is_last = idx + 1 == parts.len();
        let ok = is_single_quoted_str(trimmed)
            || parse_url(trimmed).is_some()
            || (is_last && parse_color(trimmed, env.1).is_some());
        if !ok {
            return None;
        }
    }
    let last = parts.last().copied()?.trim_ascii();
    if parts.len() == 1 {
        if let Some(ColorValue::Rgba(c)) = parse_color(last, env.1) {
            return Some(BgImage::Raw(format!(
                "image({})",
                crate::computed::serialize::fmt_color(crate::computed::Rgba8(c))
            )));
        }
    }
    Some(BgImage::Raw(format!("image({})", args.trim_ascii())))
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
    let parts = split_tokens(args, Sep::Comma, env.2, true)?;
    let first = *parts.first()?;
    let (dir, from_deg, prelude, interp, rest) = match kind {
        GradientKind::Linear => match linear_prefix(first, env) {
            Some((dir, interp)) => (dir, 0.0, String::new(), interp, parts.get(1..)?),
            None => (LineDir::Angle(180.0), 0.0, String::new(), None, &parts[..]),
        },
        GradientKind::Radial => match radial_prefix(first, env) {
            Some((pre, interp)) => (LineDir::Angle(0.0), 0.0, pre, interp, parts.get(1..)?),
            None => (LineDir::Angle(0.0), 0.0, String::new(), None, &parts[..]),
        },
        GradientKind::Conic => match conic_prefix(first, env) {
            Some((from, pos, interp)) => (LineDir::Angle(0.0), from, pos, interp, parts.get(1..)?),
            None => (LineDir::Angle(0.0), 0.0, String::new(), None, &parts[..]),
        },
    };
    if rest.is_empty() || rest.len() > MAX_GRADIENT_STOPS {
        return None;
    }
    let conic = matches!(kind, GradientKind::Conic);
    let stops = gradient_items(rest, conic, env)?;
    let interp = interp.unwrap_or_else(|| InterpMethod::default_for(&stops));
    Some(match kind {
        GradientKind::Linear => BgImage::LinearGradient {
            dir,
            stops,
            repeating,
            interp,
        },
        GradientKind::Radial => BgImage::RadialGradient {
            prelude,
            stops,
            repeating,
            interp,
        },
        GradientKind::Conic => BgImage::ConicGradient {
            from_deg,
            pos: prelude,
            stops,
            repeating,
            interp,
        },
    })
}

#[cold]
#[inline(never)]
fn gradient_items(parts: &[&str], conic: bool, env: &Env) -> Option<Vec<GradientStop>> {
    let mut items = Vec::new();
    let mut seen_stop = false;
    for part in parts {
        let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
        let first = *tokens.first()?;
        if seen_stop && tokens.len() == 1 {
            if let Some(position) = stop_position(first, conic, env) {
                items.push(GradientStop::Hint(position));
                seen_stop = false;
                continue;
            }
        }
        let color = stop_color(first, env)?;
        let position = match tokens.len() {
            1 => None,
            2 => Some(stop_position(tokens[1], conic, env)?),
            3 => {
                let first = stop_position(tokens[1], conic, env)?;
                let second = stop_position(tokens[2], conic, env)?;
                items.push(GradientStop::Stop {
                    color,
                    position: Some(first),
                });
                Some(second)
            }
            _ => return None,
        };
        items.push(GradientStop::Stop { color, position });
        seen_stop = true;
    }
    (seen_stop && !items.is_empty()).then_some(items)
}

fn stop_color(token: &str, env: &Env) -> Option<Option<Color>> {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    Some(match parse_specified_color(token, env.1, &eval, &limits)? {
        SpecifiedColor::Absolute(color) => Some(color),
        SpecifiedColor::CurrentColor | SpecifiedColor::System(_) => None,
        SpecifiedColor::Expr(expr) => {
            Some(expr.resolve(Color::BLACK, &|_| Color::BLACK, &eval, &limits))
        }
    })
}

fn stop_position(token: &str, conic: bool, env: &Env) -> Option<StopPos> {
    if let Some(lp) = length(token, env) {
        return Some(StopPos::Lp(lp));
    }
    if !conic {
        return None;
    }
    Some(StopPos::Angle(parse_angle_deg(token, env.0, env.2)?))
}

fn parse_interp(tokens: &[&str], idx: &mut usize) -> Option<InterpMethod> {
    if !tokens.get(*idx)?.eq_ignore_ascii_case("in") {
        return None;
    }
    let space = ColorSpace::parse(tokens.get(*idx + 1)?)?;
    let mut next = *idx + 2;
    let mut hue = HueMethod::Shorter;
    if space.is_polar() {
        if let Some(method) = tokens.get(next).and_then(|t| HueMethod::parse(t)) {
            if tokens
                .get(next + 1)
                .is_some_and(|t| t.eq_ignore_ascii_case("hue"))
            {
                hue = method;
                next += 2;
            }
        }
    }
    *idx = next;
    Some(InterpMethod { space, hue })
}

fn interp_at(tokens: &[&str], idx: &mut usize) -> Option<InterpMethod> {
    let start = *idx;
    let result = parse_interp(tokens, idx);
    if result.is_none() {
        *idx = start;
    }
    result
}

#[cold]
#[inline(never)]
fn linear_prefix(part: &str, env: &Env) -> Option<(LineDir, Option<InterpMethod>)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    let mut idx = 0usize;
    let mut interp = interp_at(&tokens, &mut idx);
    let mut dir = None;
    if idx < tokens.len() {
        if let Some((value, used)) = line_direction(&tokens[idx..], env) {
            dir = Some(value);
            idx += used;
        }
    }
    if dir.is_some() && interp.is_none() {
        interp = interp_at(&tokens, &mut idx);
    }
    (idx == tokens.len() && !tokens.is_empty())
        .then_some((dir.unwrap_or(LineDir::Angle(180.0)), interp))
}

fn line_direction(tokens: &[&str], env: &Env) -> Option<(LineDir, usize)> {
    let first = *tokens.first()?;
    if !first.eq_ignore_ascii_case("to") {
        return Some((LineDir::Angle(parse_angle_deg(first, env.0, env.2)?), 1));
    }
    let a = *tokens.get(1)?;
    let second = tokens.get(2).copied().filter(|token| is_side(token));
    if let Some(b) = second {
        return Some((LineDir::Side(corner_dir(a, b)?), 3));
    }
    Some((LineDir::Side(side_dir(a)?), 2))
}

fn is_side(token: &str) -> bool {
    ["top", "right", "bottom", "left"]
        .iter()
        .any(|side| token.eq_ignore_ascii_case(side))
}

fn side_dir(token: &str) -> Option<SideDir> {
    Some(match token.to_ascii_lowercase().as_str() {
        "top" => SideDir::Top,
        "right" => SideDir::Right,
        "bottom" => SideDir::Bottom,
        "left" => SideDir::Left,
        _ => return None,
    })
}

fn corner_dir(a: &str, b: &str) -> Option<SideDir> {
    let pair = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    Some(match (pair.0.as_str(), pair.1.as_str()) {
        ("top", "right") | ("right", "top") => SideDir::RightTop,
        ("bottom", "right") | ("right", "bottom") => SideDir::RightBottom,
        ("bottom", "left") | ("left", "bottom") => SideDir::LeftBottom,
        ("top", "left") | ("left", "top") => SideDir::LeftTop,
        _ => return None,
    })
}

#[cold]
#[inline(never)]
fn radial_prefix(part: &str, env: &Env) -> Option<(String, Option<InterpMethod>)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    if tokens.is_empty() {
        return None;
    }
    let mut idx = 0usize;
    let mut interp = interp_at(&tokens, &mut idx);
    let mut has = false;
    let mut prelude = String::new();
    if let Some(next) = ending_shape_end(&tokens, idx, env) {
        prelude = format_ending_shape(&tokens[idx..next], env);
        idx = next;
        has = true;
    }
    if let Some(next) = at_position_end(&tokens, idx, env) {
        let pos = format_at_position(&tokens[idx + 1..next], env);
        if !pos.is_empty() {
            if !prelude.is_empty() {
                prelude.push(' ');
            }
            prelude.push_str(&pos);
        }
        idx = next;
        has = true;
    }
    if has && interp.is_none() {
        interp = interp_at(&tokens, &mut idx);
    }
    (idx == tokens.len()).then_some((prelude, interp))
}

#[cold]
#[inline(never)]
fn conic_prefix(part: &str, env: &Env) -> Option<(f32, String, Option<InterpMethod>)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    if tokens.is_empty() {
        return None;
    }
    let mut idx = 0usize;
    let mut interp = interp_at(&tokens, &mut idx);
    let mut has = false;
    let mut from = 0.0;
    let mut pos = String::new();
    if tokens
        .get(idx)
        .is_some_and(|t| t.eq_ignore_ascii_case("from"))
    {
        from = parse_angle_deg(tokens.get(idx + 1)?, env.0, env.2)?;
        idx += 2;
        has = true;
    }
    if let Some(next) = at_position_end(&tokens, idx, env) {
        pos = format_at_position(&tokens[idx + 1..next], env);
        idx = next;
        has = true;
    }
    if has && interp.is_none() {
        interp = interp_at(&tokens, &mut idx);
    }
    (idx == tokens.len()).then_some((from, pos, interp))
}

fn fmt_resolved_lp(lp: ResolvedLengthPct, clamp_nonneg: bool) -> String {
    match lp {
        ResolvedLengthPct::Px(px) => {
            let v = if clamp_nonneg { px.max(0.0) } else { px };
            format!("{}px", fmt_num(v))
        }
        ResolvedLengthPct::Pct(pct) => {
            let v = if clamp_nonneg { pct.max(0.0) } else { pct };
            format!("{}%", fmt_num(v))
        }
        ResolvedLengthPct::Calc { px, pct } => {
            format!("calc({}% + {}px)", fmt_num(pct), fmt_num(px))
        }
    }
}

fn format_ending_shape(tokens: &[&str], env: &Env) -> String {
    let mut shape: Option<&str> = None;
    let mut extent: Option<&str> = None;
    let mut sizes: Vec<ResolvedLengthPct> = Vec::new();
    for &t in tokens {
        if t.eq_ignore_ascii_case("circle") {
            shape = Some("circle");
        } else if t.eq_ignore_ascii_case("ellipse") {
            shape = Some("ellipse");
        } else if is_extent(t) {
            extent = Some(t);
        } else if let Some(lp) = parse_length_or_pct(t, env.0, env.2) {
            sizes.push(lp);
        }
    }
    if sizes.len() == 1 {
        return fmt_resolved_lp(sizes[0], true);
    }
    if sizes.len() == 2 {
        return format!(
            "{} {}",
            fmt_resolved_lp(sizes[0], true),
            fmt_resolved_lp(sizes[1], true)
        );
    }
    let is_circle = shape == Some("circle");
    let ext = extent.and_then(|e| {
        if e.eq_ignore_ascii_case("farthest-corner") {
            None
        } else {
            Some(e.to_ascii_lowercase())
        }
    });
    match (is_circle, ext) {
        (true, Some(e)) => format!("circle {e}"),
        (true, None) => "circle".to_owned(),
        (false, Some(e)) => e,
        (false, None) => String::new(),
    }
}

fn pos_kw_or_lp(tok: &str, env: &Env) -> String {
    if tok.eq_ignore_ascii_case("left") || tok.eq_ignore_ascii_case("top") {
        return "0%".to_owned();
    }
    if tok.eq_ignore_ascii_case("center") {
        return "50%".to_owned();
    }
    if tok.eq_ignore_ascii_case("right") || tok.eq_ignore_ascii_case("bottom") {
        return "100%".to_owned();
    }
    if let Some(lp) = parse_length_or_pct(tok, env.0, env.2) {
        return fmt_resolved_lp(lp, false);
    }
    tok.to_ascii_lowercase()
}

fn format_at_position(tokens: &[&str], env: &Env) -> String {
    let (x, y) = match tokens.len() {
        1 => {
            let t = tokens[0];
            if t.eq_ignore_ascii_case("top") || t.eq_ignore_ascii_case("bottom") {
                ("50%".to_owned(), pos_kw_or_lp(t, env))
            } else {
                (pos_kw_or_lp(t, env), "50%".to_owned())
            }
        }
        2 => {
            let (a, b) = (tokens[0], tokens[1]);
            let swapped = a.eq_ignore_ascii_case("top")
                || a.eq_ignore_ascii_case("bottom")
                || b.eq_ignore_ascii_case("left")
                || b.eq_ignore_ascii_case("right");
            if swapped {
                (pos_kw_or_lp(b, env), pos_kw_or_lp(a, env))
            } else {
                (pos_kw_or_lp(a, env), pos_kw_or_lp(b, env))
            }
        }
        _ => {
            let joined: Vec<String> = tokens.iter().map(|t| pos_kw_or_lp(t, env)).collect();
            return format!("at {}", joined.join(" "));
        }
    };
    if x == "50%" && y == "50%" {
        String::new()
    } else {
        format!("at {x} {y}")
    }
}

const SHAPE_EXTENTS: [&str; 4] = [
    "closest-side",
    "farthest-side",
    "closest-corner",
    "farthest-corner",
];

fn is_extent(token: &str) -> bool {
    SHAPE_EXTENTS
        .iter()
        .any(|extent| token.eq_ignore_ascii_case(extent))
}

fn nonneg_lp(token: &str, env: &Env) -> Option<LengthPct> {
    let value = length(token, env)?;
    let negative = matches!(value, LengthPct::Px(v) | LengthPct::Pct(v) if v < 0.0);
    (!negative || token.contains('(')).then_some(value)
}

fn ending_shape_end(tokens: &[&str], start: usize, env: &Env) -> Option<usize> {
    let tok = *tokens.get(start)?;
    let mut i = start;
    if is_extent(tok) {
        i += 1;
        if tokens
            .get(i)
            .is_some_and(|t| t.eq_ignore_ascii_case("circle") || t.eq_ignore_ascii_case("ellipse"))
        {
            i += 1;
        }
        return Some(i);
    }
    if tok.eq_ignore_ascii_case("circle") {
        i += 1;
        if tokens.get(i).is_some_and(|t| is_extent(t)) {
            return Some(i + 1);
        }
        if tokens
            .get(i)
            .is_some_and(|t| parse_px_nonneg(t, env.0, env.2).is_some())
        {
            return Some(i + 1);
        }
        return Some(i);
    }
    if tok.eq_ignore_ascii_case("ellipse") {
        i += 1;
        if tokens.get(i).is_some_and(|t| is_extent(t)) {
            return Some(i + 1);
        }
        if let (Some(x), Some(y)) = (tokens.get(i), tokens.get(i + 1)) {
            if nonneg_lp(x, env).is_some() && nonneg_lp(y, env).is_some() {
                return Some(i + 2);
            }
        }
        return Some(i);
    }
    if parse_px_nonneg(tok, env.0, env.2).is_some() {
        i += 1;
        if tokens.get(i).is_some_and(|t| nonneg_lp(t, env).is_some()) {
            i += 1;
            if tokens
                .get(i)
                .is_some_and(|t| t.eq_ignore_ascii_case("ellipse"))
            {
                i += 1;
            }
            return Some(i);
        }
        if tokens
            .get(i)
            .is_some_and(|t| t.eq_ignore_ascii_case("ellipse"))
            && tokens
                .get(i + 1)
                .is_some_and(|t| nonneg_lp(t, env).is_some())
        {
            return Some(i + 2);
        }
        if tokens
            .get(i)
            .is_some_and(|t| t.eq_ignore_ascii_case("circle"))
        {
            i += 1;
        }
        return Some(i);
    }
    if !matches!(nonneg_lp(tok, env), Some(LengthPct::Pct(_))) {
        return None;
    }
    i += 1;
    let y = *tokens.get(i)?;
    if nonneg_lp(y, env).is_some() {
        i += 1;
        if tokens
            .get(i)
            .is_some_and(|t| t.eq_ignore_ascii_case("ellipse"))
        {
            i += 1;
        }
        return Some(i);
    }
    if y.eq_ignore_ascii_case("ellipse") {
        nonneg_lp(tokens.get(i + 1)?, env)?;
        return Some(i + 2);
    }
    None
}

#[derive(Clone, Copy, PartialEq)]
enum PosKind {
    Center,
    Len,
    HSide,
    VSide,
    Other,
}

fn pos_kind(token: &str, env: &Env) -> PosKind {
    if token.eq_ignore_ascii_case("center") {
        return PosKind::Center;
    }
    if length(token, env).is_some() {
        return PosKind::Len;
    }
    if ["left", "right"]
        .iter()
        .any(|k| token.eq_ignore_ascii_case(k))
    {
        return PosKind::HSide;
    }
    if ["top", "bottom"]
        .iter()
        .any(|k| token.eq_ignore_ascii_case(k))
    {
        return PosKind::VSide;
    }
    PosKind::Other
}

fn pos_component(tokens: &[&str], i: &mut usize, side: PosKind, env: &Env) -> Option<u8> {
    let kind = pos_kind(tokens.get(*i)?, env);
    if kind == PosKind::Center || kind == PosKind::Len {
        *i += 1;
        return Some(1);
    }
    if kind != side {
        return None;
    }
    *i += 1;
    if tokens
        .get(*i)
        .is_some_and(|t| pos_kind(t, env) == PosKind::Len)
    {
        *i += 1;
        return Some(2);
    }
    Some(1)
}

fn position_counts(tokens: &[&str], i: &mut usize, env: &Env) -> Option<(u8, u8)> {
    let start = *i;
    let kind = pos_kind(tokens.get(start)?, env);
    if let Some(xc) = pos_component(tokens, i, PosKind::HSide, env) {
        if kind == PosKind::Center {
            let after = *i;
            if let Some(yc) = pos_component(tokens, i, PosKind::VSide, env) {
                return Some((xc, yc));
            }
            *i = after;
            if let Some(x2) = pos_component(tokens, i, PosKind::HSide, env) {
                return Some((x2, 1));
            }
            *i = after;
            return Some((xc, 1));
        }
        if kind == PosKind::HSide {
            let after = *i;
            if tokens
                .get(after)
                .is_some_and(|t| t.eq_ignore_ascii_case("center"))
            {
                *i = after + 1;
                return Some((xc, 1));
            }
            if let Some(yc) = pos_component(tokens, i, PosKind::VSide, env) {
                return Some((xc, yc));
            }
            *i = after;
            return Some((1, 1));
        }
        let after = *i;
        if let Some(yc) = pos_component(tokens, i, PosKind::VSide, env) {
            return Some((xc, yc));
        }
        *i = after;
        if tokens
            .get(after)
            .is_some_and(|t| pos_kind(t, env) == PosKind::Len)
            || tokens
                .get(after)
                .is_some_and(|t| t.eq_ignore_ascii_case("center"))
        {
            *i = after + 1;
        }
        return Some((xc, 1));
    }
    *i = start;
    if kind != PosKind::VSide {
        return None;
    }
    let after_kw = start + 1;
    *i = after_kw;
    let yc = if tokens
        .get(*i)
        .is_some_and(|t| pos_kind(t, env) == PosKind::Len)
    {
        *i += 1;
        2
    } else {
        1
    };
    if tokens
        .get(*i)
        .is_some_and(|t| t.eq_ignore_ascii_case("center"))
    {
        *i += 1;
        return Some((1, yc));
    }
    if let Some(xc) = pos_component(tokens, i, PosKind::HSide, env) {
        return Some((xc, yc));
    }
    *i = after_kw;
    Some((1, 1))
}

fn at_position_end(tokens: &[&str], start: usize, env: &Env) -> Option<usize> {
    if !tokens.get(start)?.eq_ignore_ascii_case("at") {
        return None;
    }
    let mut i = start + 1;
    let counts = position_counts(tokens, &mut i, env)?;
    (counts.0 == counts.1).then_some(i)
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
            BgImage::LinearGradient { dir: LineDir::Side(SideDir::Right), stops, .. }
                if stops.len() == 2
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
            BgImage::LinearGradient { dir: LineDir::Angle(angle), .. } if (*angle - 90.0).abs() < 1e-3
        ));
    }

    #[test]
    fn rejects_too_many_stops() {
        let stops = ["red"; MAX_GRADIENT_STOPS + 1].join(", ");
        assert_eq!(images(&format!("linear-gradient({stops})")), None);
    }
}
