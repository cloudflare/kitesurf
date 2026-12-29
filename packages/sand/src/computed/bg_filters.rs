// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parsers and writers for CSS filter lists and background images.

use super::legacy_gradients::Legacy;
use super::serialize::{fmt_num, write_length};
use super::shapes::{
    function, parse_angle_deg, parse_angle_deg_at_depth, parse_px_length, parse_px_nonneg,
    parse_px_nonneg_at_depth, parse_url, single_arg, split_tokens, write_position, RaySize, Sep,
};
use crate::cascade::apply::parse::resolve_color_ref;
use crate::computed::types::{canon_f32, keyword_enum, ColorRef, LengthPct};
use crate::computed::StylePool;
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::{closer_delim, opener_closer};
use crate::properties::ext::value::serialize_string;
use crate::syntax::TokenKind;
use crate::values::calc::{
    calc_length_to_length_pct, eval_number_or_percentage, is_math_function,
    parse_length_or_pct_tree_depth, strip_prefix_ci, CalcNode, EvalContext,
};
use crate::values::color::serialize::push_f32_css;
use crate::values::color::{
    parse_color_at_depth, parse_specified_color_at_depth, Color, ColorSpace, ColorValue,
    SpecifiedColor, MAX_COLOR_DEPTH,
};

fn wrapped(prefix: &str, body: &str, suffix: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + body.len() + suffix.len());
    out.push_str(prefix);
    out.push_str(body);
    out.push_str(suffix);
    out
}
#[derive(Clone, Copy)]
pub(crate) struct Env<'a>(
    pub(crate) &'a EvalContext,
    pub(crate) bool,
    pub(crate) &'a StyleLimits,
    pub(crate) u8,
);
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
        color: ColorRef,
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
    pub(crate) fn name(self) -> &'static str {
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
                push_f32_css(out, canon_f32(angle));
                out.push_str("deg");
            }
            Self::Side(side) => out.push_str(side.name()),
        }
    }
}
keyword_enum! {
    HueMethod {
        Shorter => "shorter", Longer => "longer", Increasing => "increasing",
        Decreasing => "decreasing", Specified => "specified",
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
            out.push_str(self.hue.as_str());
            out.push_str(" hue");
        }
    }
}
pub(crate) fn write_stop_color(
    color: Option<Color>,
    current: Option<ColorRef>,
    pool: &StylePool,
    out: &mut String,
) {
    match color {
        Some(color) => color.write(out),
        None => match current {
            Some(current) => pool.write_color(current, out),
            None => out.push_str("currentcolor"),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CrossFadeProgress {
    Number(f32),
    Percent(f32),
}
impl CrossFadeProgress {
    pub fn write(self, out: &mut String) {
        match self {
            Self::Number(value) => out.push_str(&fmt_num(value)),
            Self::Percent(value) => {
                out.push_str(&fmt_num(value * 100.0));
                out.push('%');
            }
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ImageSetItem {
    pub image: BgImage,
    pub resolution: Option<String>,
    pub type_fn: Option<String>,
}
keyword_enum! {
    RadialExtent {
        ClosestSide => "closest-side", ClosestCorner => "closest-corner",
        FarthestSide => "farthest-side", FarthestCorner => "farthest-corner",
    }
}
/// Radial gradient ending shape: a radius, two radii, or a keyword extent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RadialShape {
    Circle(LengthPct),
    Ellipse(LengthPct, LengthPct),
    Extent { circle: bool, extent: RadialExtent },
}
impl Default for RadialShape {
    fn default() -> Self {
        Self::Extent {
            circle: false,
            extent: RadialExtent::FarthestCorner,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum BgImage {
    None,
    Url(String),
    Raw(String),
    ImageSet(Vec<ImageSetItem>),
    CrossFade(Vec<BgImage>, CrossFadeProgress),
    LinearGradient {
        dir: LineDir,
        stops: Vec<GradientStop>,
        repeating: bool,
        interp: InterpMethod,
        legacy: Option<Legacy>,
    },
    RadialGradient {
        shape: RadialShape,
        position: Option<(LengthPct, LengthPct)>,
        stops: Vec<GradientStop>,
        repeating: bool,
        interp: InterpMethod,
        legacy: Option<Legacy>,
    },
    ConicGradient {
        from_deg: f32,
        position: Option<(LengthPct, LengthPct)>,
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
    pool: &mut StylePool,
) -> Option<Vec<FilterOp>> {
    let trimmed = input.trim_ascii();
    (!trimmed.is_empty()).then_some(())?;
    if crate::ascii::eq_ci(trimmed, "none") {
        return Some(Vec::new());
    }
    let env = Env(ctx, dark_mode, limits, 0);
    let mut ops = Vec::new();
    for token in split_tokens(trimmed, Sep::Whitespace, limits, false)? {
        let op = if let Some(url) = parse_url(token) {
            FilterOp::Url(url)
        } else {
            filter_token(token, &env, pool)?
        };
        ops.push(op);
    }
    Some(ops)
}
#[derive(Clone, Copy)]
enum FilterMode {
    Length,
    Factor(bool),
    Angle,
    Shadow,
}
struct FilterSpec {
    name: &'static str,
    mode: FilterMode,
    suffix: &'static str,
    make: Option<fn(f32) -> FilterOp>,
}
static FILTER_SPECS: [FilterSpec; 10] = [
    FilterSpec {
        name: "blur",
        mode: FilterMode::Length,
        suffix: "px",
        make: Some(FilterOp::Blur),
    },
    FilterSpec {
        name: "brightness",
        mode: FilterMode::Factor(false),
        suffix: "",
        make: Some(FilterOp::Brightness),
    },
    FilterSpec {
        name: "contrast",
        mode: FilterMode::Factor(false),
        suffix: "",
        make: Some(FilterOp::Contrast),
    },
    FilterSpec {
        name: "saturate",
        mode: FilterMode::Factor(false),
        suffix: "",
        make: Some(FilterOp::Saturate),
    },
    FilterSpec {
        name: "grayscale",
        mode: FilterMode::Factor(true),
        suffix: "",
        make: Some(FilterOp::Grayscale),
    },
    FilterSpec {
        name: "invert",
        mode: FilterMode::Factor(true),
        suffix: "",
        make: Some(FilterOp::Invert),
    },
    FilterSpec {
        name: "opacity",
        mode: FilterMode::Factor(true),
        suffix: "",
        make: Some(FilterOp::Opacity),
    },
    FilterSpec {
        name: "sepia",
        mode: FilterMode::Factor(true),
        suffix: "",
        make: Some(FilterOp::Sepia),
    },
    FilterSpec {
        name: "hue-rotate",
        mode: FilterMode::Angle,
        suffix: "deg",
        make: Some(FilterOp::HueRotate),
    },
    FilterSpec {
        name: "drop-shadow",
        mode: FilterMode::Shadow,
        suffix: "",
        make: None,
    },
];
#[cold]
#[inline(never)]
fn filter_token(token: &str, env: &Env, pool: &mut StylePool) -> Option<FilterOp> {
    let (name, args) = function(token)?;
    let spec = FILTER_SPECS
        .iter()
        .find(|spec| crate::ascii::eq_ci(name, spec.name))?;
    let empty = args.trim_ascii().is_empty();
    let value = match spec.mode {
        FilterMode::Length => {
            if empty {
                0.0
            } else {
                parse_px_nonneg(single_arg(args, env.2)?, env.0, env.2)?
            }
        }
        FilterMode::Factor(zero_to_one) => factor(args, env, empty, zero_to_one)?,
        FilterMode::Angle => {
            if empty {
                0.0
            } else {
                parse_angle_deg(single_arg(args, env.2)?, env.0, env.2)?
            }
        }
        FilterMode::Shadow => return drop_shadow(args, env, pool),
    };
    Some((spec.make?)(value))
}
fn number_or_percentage(token: &str, env: &Env) -> Option<f32> {
    let narrowed = eval_number_or_percentage(token.trim_ascii(), env.0, env.2)? as f32;
    narrowed.is_finite().then_some(narrowed)
}
fn factor(args: &str, env: &Env, empty: bool, zero_to_one: bool) -> Option<f32> {
    if empty {
        return Some(1.0);
    }
    let token = single_arg(args, env.2)?;
    let value = number_or_percentage(token, env)?;
    if value < 0.0 && !token.contains('(') {
        return None;
    }
    Some(if zero_to_one {
        value.clamp(0.0, 1.0)
    } else {
        value.max(0.0)
    })
}
#[cold]
#[inline(never)]
fn drop_shadow(args: &str, env: &Env, pool: &mut StylePool) -> Option<FilterOp> {
    let tokens = split_tokens(args, Sep::Whitespace, env.2, false)?;
    if tokens.is_empty() {
        return None;
    }
    let (mut idx, mut color, mut color_set) = (0usize, ColorRef::CURRENT, false);
    if let Some(c) = tokens
        .first()
        .and_then(|tok| resolve_color_ref(tok, env.1, ColorRef::BLACK, env.0, env.2, pool))
    {
        color = c;
        color_set = true;
        idx = 1;
    }
    let offset_x = parse_px_length(tokens.get(idx)?, env.0, env.2)?;
    let offset_y = parse_px_length(tokens.get(idx + 1)?, env.0, env.2)?;
    idx += 2;
    let mut blur = 0.0;
    if let Some(value) = tokens
        .get(idx)
        .and_then(|t| parse_px_nonneg(t, env.0, env.2))
    {
        blur = value;
        idx += 1;
    }
    if !color_set && idx < tokens.len() {
        if let Some(c) = tokens
            .get(idx)
            .and_then(|tok| resolve_color_ref(tok, env.1, ColorRef::BLACK, env.0, env.2, pool))
        {
            color = c;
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
fn length(token: &str, env: &Env, pool: &mut StylePool) -> Option<LengthPct> {
    let s = token.trim_ascii();
    if s == "0" || s == "-0" {
        return Some(LengthPct::Px(0.0));
    }
    let value = parse_length_or_pct_tree_depth(s, env.0, env.2, usize::from(env.3))?;
    calc_length_to_length_pct(value, pool, false)
}

fn is_length_token(token: &str, env: &Env) -> bool {
    let s = token.trim_ascii();
    s == "0"
        || s == "-0"
        || parse_length_or_pct_tree_depth(s, env.0, env.2, usize::from(env.3)).is_some()
}
#[cold]
#[inline(never)]
pub fn parse_background_images(
    input: &str,
    ctx: &EvalContext,
    dark_mode: bool,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<Vec<BgImage>> {
    let trimmed = input.trim_ascii();
    (!trimmed.is_empty()).then_some(())?;
    let env = Env(ctx, dark_mode, limits, 0);
    let mut images = Vec::new();
    for layer in split_tokens(trimmed, Sep::Comma, limits, false)? {
        images.push(bg_layer(layer, &env, false, pool)?);
    }
    Some(images)
}
pub(crate) fn trim_unescaped_end(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        let mut slashes = 0usize;
        let mut at = end - 1;
        while at > 0 && bytes[at - 1] == b'\\' {
            slashes += 1;
            at -= 1;
        }
        if slashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    s.get(..end).unwrap_or(s)
}
#[cold]
#[inline(never)]
fn bg_layer(layer: &str, env: &Env, in_image_set: bool, pool: &mut StylePool) -> Option<BgImage> {
    let max_depth = usize::from(env.2.max_nesting_depth).min(usize::from(MAX_COLOR_DEPTH));
    if usize::from(env.3) > max_depth {
        return None;
    }
    let s = layer.trim_ascii();
    if crate::ascii::eq_ci(s, "none") {
        return Some(BgImage::None);
    }
    if let Some(url) = parse_url(s) {
        return Some(BgImage::Url(url));
    }
    let (name, args) = function(s)?;
    if crate::ascii::eq_ci(name, "paint") {
        let first = args.split(',').next()?.trim_ascii();
        let valid = !first.is_empty()
            && first
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && first.bytes().next().is_some_and(|b| !b.is_ascii_digit());
        if valid {
            let tail = trim_unescaped_end(args.trim_ascii_start());
            let text = wrapped("paint(", tail, ")");
            return is_complete_function(&text, env.2).then_some(BgImage::Raw(text));
        }
        return None;
    }
    if crate::ascii::eq_ci(name, "light-dark") {
        let parts = split_tokens(args, Sep::Comma, env.2, false)?;
        if parts.len() != 2 {
            return None;
        }
        let [a, b] = parts.as_slice() else {
            return None;
        };
        let deeper = Env(env.0, env.1, env.2, env.3.saturating_add(1));
        let a = bg_layer(a, &deeper, in_image_set, pool)?;
        let b = bg_layer(b, &deeper, in_image_set, pool)?;
        let chosen = if env.1 { b } else { a };
        if matches!(chosen, BgImage::None) {
            return Some(BgImage::Raw("image(rgba(0, 0, 0, 0))".to_owned()));
        }
        return Some(chosen);
    }
    if crate::ascii::eq_ci(name, "image-set") || crate::ascii::eq_ci(name, "-webkit-image-set") {
        if in_image_set {
            return None;
        }
        return parse_image_set(args, env, true, pool);
    }
    if crate::ascii::eq_ci(name, "-webkit-cross-fade") {
        let parts = split_tokens(args, Sep::Comma, env.2, false)?;
        let [first, second, progress] = parts.as_slice() else {
            return None;
        };
        let deeper = Env(env.0, env.1, env.2, env.3.saturating_add(1));
        let mut image = |part: &str| bg_layer(part, &deeper, false, pool);
        let images = vec![image(first)?, image(second)?];
        let raw = progress.trim_ascii();
        let value = number_or_percentage(raw, env)?.clamp(0.0, 1.0);
        let progress = if is_math_function(raw) {
            CrossFadeProgress::Percent(value)
        } else {
            CrossFadeProgress::Number(value)
        };
        return Some(BgImage::CrossFade(images, progress));
    }
    if crate::ascii::eq_ci(name, "image") {
        return parse_image_fn(args, env, pool);
    }
    if let Some(rest) = strip_prefix_ci(name, "-webkit-") {
        return super::legacy_gradients::parse(rest, args, env, pool);
    }
    let (repeating, base) = match strip_prefix_ci(name, "repeating-") {
        Some(rest) => (true, rest),
        None => (false, name),
    };
    gradient(base, args, repeating, env, pool)
}
fn has_res_unit(s: &str) -> bool {
    ["dppx", "dpi", "dpcm"].iter().any(|u| s.contains(u))
        || s.as_bytes()
            .windows(2)
            .any(|w| matches!(w, [a, b] if a.is_ascii_digit() && *b == b'x'))
}
fn spaced_op(b: &[u8], i: usize) -> bool {
    i > 0 && b.get(i - 1) == Some(&b' ') && b.get(i + 1) == Some(&b' ')
}
#[cold]
#[inline(never)]
fn is_calc_resolution(inner: &str) -> bool {
    if !has_res_unit(inner) {
        return false;
    }
    let b = inner.as_bytes();
    let (mut depth, mut start, mut i) = (0usize, 0usize, 0usize);
    while i < b.len() {
        let Some(&byte) = b.get(i) else {
            break;
        };
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'+' | b'-' if depth == 0 && spaced_op(b, i) => {
                let Some(p) = inner.get(start..i) else {
                    return false;
                };
                let p = p.trim_ascii();
                if !p.is_empty() && !has_res_unit(p) {
                    return false;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let Some(tail) = inner.get(start..) else {
        return false;
    };
    let tail = tail.trim_ascii();
    tail.is_empty() || has_res_unit(tail)
}
fn is_resolution(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    if let Some(inner) = low.strip_prefix("calc(").and_then(|s| s.strip_suffix(')')) {
        return is_calc_resolution(inner);
    }
    ["dppx", "dpi", "dpcm", "x"].iter().any(|suf| {
        low.strip_suffix(suf)
            .and_then(crate::ascii::parse_css_f32)
            .is_some_and(|v| v.is_finite() && v >= 0.0)
    })
}
/// True when `text` is one balanced function token with no bad string or url, so it
/// can be written after a property name without escaping into the next rule.
#[cold]
#[inline(never)]
fn is_complete_function(text: &str, limits: &StyleLimits) -> bool {
    if text.contains('\0') {
        return false;
    }
    crate::syntax::tokenizer::with_tokens(text, limits, |tokens| {
        let Some((eof, body)) = tokens.split_last() else {
            return false;
        };
        if eof.kind != TokenKind::Eof {
            return false;
        }
        let mut stack: Vec<u8> = Vec::new();
        for (index, token) in body.iter().enumerate() {
            match token.kind {
                TokenKind::BadString | TokenKind::BadUrl => return false,
                kind => {
                    if let Some(closer) = opener_closer(kind) {
                        stack.push(closer);
                    } else if let Some(delim) = closer_delim(kind) {
                        if stack.pop() != Some(delim) {
                            return false;
                        }
                    }
                }
            }
            if stack.is_empty() && index + 1 != body.len() {
                return false;
            }
        }
        stack.is_empty()
    })
}
/// True when `tok` is exactly one complete quoted string token; a probe token after it
/// must still be seen, which an unterminated string would swallow.
#[cold]
#[inline(never)]
fn is_single_quoted_str(tok: &str, limits: &StyleLimits) -> bool {
    let mut probe = String::with_capacity(tok.len() + 1);
    probe.push_str(tok);
    probe.push(';');
    crate::syntax::tokenizer::with_tokens(&probe, limits, |tokens| {
        matches!(tokens, [string, semicolon, eof]
            if string.kind == TokenKind::String
                && string.span.start == 0
                && string.span.end as usize == tok.len()
                && semicolon.kind == TokenKind::Semicolon
                && eof.kind == TokenKind::Eof)
    })
}
fn parse_quoted_string(tok: &str) -> Option<String> {
    let inner = tok.get(1..tok.len().checked_sub(1)?)?;
    Some(crate::syntax::unescape_css(inner).into_owned())
}
fn is_type_fn(tok: &str, limits: &StyleLimits) -> bool {
    function(tok).is_some_and(|(n, a)| {
        crate::ascii::eq_ci(n, "type") && is_single_quoted_str(a.trim_ascii(), limits)
    })
}
#[cold]
#[inline(never)]
fn parse_image_set(
    args: &str,
    env: &Env,
    in_image_set: bool,
    pool: &mut StylePool,
) -> Option<BgImage> {
    if !is_complete_function(&wrapped("image-set(", args, ")"), env.2) {
        return None;
    }
    let items = split_tokens(args, Sep::Comma, env.2, false)?;
    if items.is_empty() {
        return None;
    }
    let deeper = Env(env.0, env.1, env.2, env.3.saturating_add(1));
    let mut out = Vec::with_capacity(items.len());
    for item in &items {
        let toks = split_tokens(item, Sep::Whitespace, env.2, false)?;
        let &first = toks.first()?;
        if toks.len() > 3 {
            return None;
        }
        let image = if is_single_quoted_str(first, env.2) {
            BgImage::Url(parse_quoted_string(first)?)
        } else {
            let image = bg_layer(first, &deeper, in_image_set, pool)?;
            if matches!(image, BgImage::None) {
                return None;
            }
            image
        };
        let (mut resolution, mut type_fn) = (None, None);
        for &tok in toks.get(1..).unwrap_or(&[]) {
            if resolution.is_none() && is_resolution(tok) {
                resolution = Some(canon_resolution(tok));
            } else if type_fn.is_none() && is_type_fn(tok, env.2) {
                type_fn = Some(tok.to_owned());
            } else {
                return None;
            }
        }
        out.push(ImageSetItem {
            image,
            resolution,
            type_fn,
        });
    }
    Some(BgImage::ImageSet(out))
}
fn canon_resolution(tok: &str) -> String {
    let lower = tok.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix('x').filter(|_| !lower.ends_with("dppx")) {
        return wrapped("", num, "dppx");
    }
    tok.to_owned()
}
#[cold]
#[inline(never)]
fn image_color(token: &str, env: &Env, pool: &mut StylePool) -> Option<ColorValue> {
    parse_color_at_depth(token, env.1, env.0, env.2, env.3, Some(pool))
}
#[cold]
#[inline(never)]
fn parse_image_fn(args: &str, env: &Env, pool: &mut StylePool) -> Option<BgImage> {
    let parts = split_tokens(args, Sep::Comma, env.2, false)?;
    if parts.is_empty() {
        return None;
    }
    let mut single_color = None;
    for (idx, part) in parts.iter().enumerate() {
        let trimmed = part.trim_ascii();
        let is_last = idx + 1 == parts.len();
        if is_single_quoted_str(trimmed, env.2) || parse_url(trimmed).is_some() {
            continue;
        }
        if !is_last {
            return None;
        }
        if let ColorValue::Rgba(color) = image_color(trimmed, env, pool)? {
            single_color = Some(color).filter(|_| parts.len() == 1);
        }
    }
    if let Some(c) = single_color {
        let color = crate::computed::serialize::fmt_color(crate::computed::Rgba8(c));
        return Some(BgImage::Raw(wrapped("image(", &color, ")")));
    }
    let text = wrapped("image(", args.trim_ascii(), ")");
    is_complete_function(&text, env.2).then_some(BgImage::Raw(text))
}
#[derive(Clone, Copy)]
enum GradientKind {
    Linear,
    Radial,
    Conic,
}
struct GradientHead {
    dir: LineDir,
    from_deg: f32,
    shape: RadialShape,
    position: Option<(LengthPct, LengthPct)>,
}
type PrefixFn = fn(&str, &Env, &mut StylePool) -> Option<(GradientHead, Option<InterpMethod>)>;
struct GradientSpec {
    name: &'static str,
    kind: GradientKind,
    default_dir: LineDir,
    prefix: PrefixFn,
}
static GRADIENT_SPECS: [GradientSpec; 3] = [
    GradientSpec {
        name: "linear-gradient",
        kind: GradientKind::Linear,
        default_dir: LineDir::Angle(180.0),
        prefix: linear_prefix,
    },
    GradientSpec {
        name: "radial-gradient",
        kind: GradientKind::Radial,
        default_dir: LineDir::Angle(0.0),
        prefix: radial_prefix,
    },
    GradientSpec {
        name: "conic-gradient",
        kind: GradientKind::Conic,
        default_dir: LineDir::Angle(0.0),
        prefix: conic_prefix,
    },
];
#[cold]
#[inline(never)]
pub(crate) fn gradient(
    kind: &str,
    args: &str,
    repeating: bool,
    env: &Env,
    pool: &mut StylePool,
) -> Option<BgImage> {
    let spec = GRADIENT_SPECS
        .iter()
        .find(|spec| crate::ascii::eq_ci(kind, spec.name))?;
    let parts = split_tokens(args, Sep::Comma, env.2, true)?;
    let first = *parts.first()?;
    let (head, interp, rest) = match (spec.prefix)(first, env, pool) {
        Some((head, interp)) => (head, interp, parts.get(1..)?),
        None => (
            GradientHead {
                dir: spec.default_dir,
                from_deg: 0.0,
                shape: RadialShape::default(),
                position: None,
            },
            None,
            parts.as_slice(),
        ),
    };
    if rest.is_empty() {
        return None;
    }
    let conic = matches!(spec.kind, GradientKind::Conic);
    let stops = gradient_items(rest, conic, env, pool)?;
    let interp = interp.unwrap_or_else(|| InterpMethod::default_for(&stops));
    let GradientHead {
        dir,
        from_deg,
        shape,
        position,
    } = head;
    Some(match spec.kind {
        GradientKind::Linear => BgImage::LinearGradient {
            dir,
            stops,
            repeating,
            interp,
            legacy: None,
        },
        GradientKind::Radial => BgImage::RadialGradient {
            shape,
            position,
            stops,
            repeating,
            interp,
            legacy: None,
        },
        GradientKind::Conic => BgImage::ConicGradient {
            from_deg,
            position,
            stops,
            repeating,
            interp,
        },
    })
}

#[cold]
#[inline(never)]
fn gradient_items(
    parts: &[&str],
    conic: bool,
    env: &Env,
    pool: &mut StylePool,
) -> Option<Vec<GradientStop>> {
    let mut items = Vec::new();
    let mut seen_stop = false;
    for part in parts {
        let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
        let first = *tokens.first()?;
        if seen_stop && tokens.len() == 1 {
            if let Some(position) = stop_position(first, conic, env, pool) {
                items.push(GradientStop::Hint(position));
                seen_stop = false;
                continue;
            }
        }
        let color = stop_color(first, env, pool)?;
        let position = match tokens.len() {
            1 => None,
            2 => Some(stop_position(tokens.get(1).copied()?, conic, env, pool)?),
            3 => {
                let first = stop_position(tokens.get(1).copied()?, conic, env, pool)?;
                let second = stop_position(tokens.get(2).copied()?, conic, env, pool)?;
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
pub(crate) fn stop_color(token: &str, env: &Env, pool: &mut StylePool) -> Option<Option<Color>> {
    Some(
        match parse_specified_color_at_depth(token, env.1, env.0, env.2, env.3)? {
            SpecifiedColor::CurrentColor => None,
            spec => {
                let current = if spec.uses_current_color() {
                    pool.note_current_color_pending();
                    pool.color(env.0.current_color)
                } else {
                    Color::BLACK
                };
                Some(spec.resolve_with_palette(current, env.1, Color::BLACK, env.0, env.2))
            }
        },
    )
}
fn stop_position(token: &str, conic: bool, env: &Env, pool: &mut StylePool) -> Option<StopPos> {
    if !conic {
        return length(token, env, pool).map(StopPos::Lp);
    }
    if let Some(deg) = parse_angle_deg_at_depth(token, env.0, env.2, usize::from(env.3)) {
        return Some(StopPos::Angle(deg));
    }
    match length(token, env, pool)? {
        LengthPct::Pct(pct) => Some(StopPos::Lp(LengthPct::Pct(pct))),
        _ => None,
    }
}
#[cold]
#[inline(never)]
fn parse_interp(tokens: &[&str], idx: &mut usize) -> Option<InterpMethod> {
    if !crate::ascii::eq_ci(tokens.get(*idx)?, "in") {
        return None;
    }
    let space = ColorSpace::parse(tokens.get(*idx + 1)?)?;
    let mut next = *idx + 2;
    let mut hue = HueMethod::Shorter;
    if space.is_polar() {
        if let Some(method) = tokens.get(next).and_then(|t| HueMethod::parse(t)) {
            if tok_is(tokens, next + 1, "hue") {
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
fn finish_prefix(
    tokens: &[&str],
    mut idx: usize,
    mut interp: Option<InterpMethod>,
    has: bool,
    head: GradientHead,
) -> Option<(GradientHead, Option<InterpMethod>)> {
    if has && interp.is_none() {
        interp = interp_at(tokens, &mut idx);
    }
    (!tokens.is_empty() && idx == tokens.len()).then_some((head, interp))
}
fn parse_at_position(
    tokens: &[&str],
    idx: &mut usize,
    env: &Env,
    pool: &mut StylePool,
) -> Option<Option<(LengthPct, LengthPct)>> {
    let next = at_position_end(tokens, *idx, env)?;
    let slice = tokens.get(*idx + 1..next)?;
    let (x, y) = position_pair(slice, env, pool)?;
    *idx = next;
    let center = x == LengthPct::Pct(50.0) && y == LengthPct::Pct(50.0);
    Some((!center).then_some((x, y)))
}
#[cold]
#[inline(never)]
fn linear_prefix(
    part: &str,
    env: &Env,
    _pool: &mut StylePool,
) -> Option<(GradientHead, Option<InterpMethod>)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    let mut idx = 0usize;
    let interp = interp_at(&tokens, &mut idx);
    let mut dir = None;
    if idx < tokens.len() {
        if let Some((value, used)) = line_direction(tokens.get(idx..)?, env) {
            dir = Some(value);
            idx += used;
        }
    }
    let head = GradientHead {
        dir: dir.unwrap_or(LineDir::Angle(180.0)),
        from_deg: 0.0,
        shape: RadialShape::default(),
        position: None,
    };
    finish_prefix(&tokens, idx, interp, dir.is_some(), head)
}
#[inline(never)]
fn line_direction(tokens: &[&str], env: &Env) -> Option<(LineDir, usize)> {
    let first = *tokens.first()?;
    if !crate::ascii::eq_ci(first, "to") {
        return Some((
            LineDir::Angle(parse_angle_deg_at_depth(
                first,
                env.0,
                env.2,
                usize::from(env.3),
            )?),
            1,
        ));
    }
    let a = *tokens.get(1)?;
    let second = tokens.get(2).copied().filter(|token| is_side(token));
    if let Some(b) = second {
        return Some((LineDir::Side(corner_dir(a, b)?), 3));
    }
    Some((LineDir::Side(side_dir(a)?), 2))
}
const SIDE_DIRS: [(&str, SideDir); 4] = [
    ("top", SideDir::Top),
    ("right", SideDir::Right),
    ("bottom", SideDir::Bottom),
    ("left", SideDir::Left),
];
pub(crate) fn side_dir(token: &str) -> Option<SideDir> {
    SIDE_DIRS
        .iter()
        .find(|(name, _)| crate::ascii::eq_ci(token, name))
        .map(|(_, dir)| *dir)
}
fn is_side(token: &str) -> bool {
    side_dir(token).is_some()
}
fn is_horiz(token: &str) -> bool {
    matches!(side_dir(token), Some(SideDir::Left | SideDir::Right))
}
fn is_vert(token: &str) -> bool {
    matches!(side_dir(token), Some(SideDir::Top | SideDir::Bottom))
}
pub(crate) fn corner_dir(a: &str, b: &str) -> Option<SideDir> {
    Some(match (side_dir(a)?, side_dir(b)?) {
        (SideDir::Top, SideDir::Right) | (SideDir::Right, SideDir::Top) => SideDir::RightTop,
        (SideDir::Bottom, SideDir::Right) | (SideDir::Right, SideDir::Bottom) => {
            SideDir::RightBottom
        }
        (SideDir::Bottom, SideDir::Left) | (SideDir::Left, SideDir::Bottom) => SideDir::LeftBottom,
        (SideDir::Top, SideDir::Left) | (SideDir::Left, SideDir::Top) => SideDir::LeftTop,
        _ => return None,
    })
}
#[cold]
#[inline(never)]
fn radial_prefix(
    part: &str,
    env: &Env,
    pool: &mut StylePool,
) -> Option<(GradientHead, Option<InterpMethod>)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    let mut idx = 0usize;
    let interp = interp_at(&tokens, &mut idx);
    let mut has = false;
    let mut shape = RadialShape::default();
    if let Some(next) = ending_shape_end(&tokens, idx, env, pool) {
        shape = parse_radial_shape(tokens.get(idx..next)?, env, pool);
        idx = next;
        has = true;
    }
    let mut position = None;
    if let Some(pos) = parse_at_position(&tokens, &mut idx, env, pool) {
        position = pos;
        has = true;
    }
    let head = GradientHead {
        dir: LineDir::Angle(0.0),
        from_deg: 0.0,
        shape,
        position,
    };
    finish_prefix(&tokens, idx, interp, has, head)
}
#[cold]
#[inline(never)]
fn conic_prefix(
    part: &str,
    env: &Env,
    pool: &mut StylePool,
) -> Option<(GradientHead, Option<InterpMethod>)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    let mut idx = 0usize;
    let interp = interp_at(&tokens, &mut idx);
    let mut has = false;
    let (mut from, mut position) = (0.0, None);
    if tokens
        .get(idx)
        .is_some_and(|t| crate::ascii::eq_ci(t, "from"))
    {
        from = parse_angle_deg_at_depth(tokens.get(idx + 1)?, env.0, env.2, usize::from(env.3))?;
        idx += 2;
        has = true;
    }
    if let Some(pos) = parse_at_position(&tokens, &mut idx, env, pool) {
        position = pos;
        has = true;
    }
    let head = GradientHead {
        dir: LineDir::Angle(0.0),
        from_deg: from,
        shape: RadialShape::default(),
        position,
    };
    finish_prefix(&tokens, idx, interp, has, head)
}
fn push_num(out: &mut String, value: f32) {
    push_f32_css(out, canon_f32(value));
}
fn push_fn(out: &mut String, name: &str, value: f32, suffix: &str) {
    out.push_str(name);
    out.push('(');
    push_num(out, value);
    out.push_str(suffix);
    out.push(')');
}
fn push_url(out: &mut String, url: &str) {
    out.push_str("url(");
    serialize_string(url, out);
    out.push(')');
}
fn clamp_radial_lp(lp: LengthPct, pool: &mut StylePool) -> LengthPct {
    match lp {
        LengthPct::Px(v) => LengthPct::Px(v.max(0.0)),
        LengthPct::Pct(v) => LengthPct::Pct(v.max(0.0)),
        LengthPct::Expr(id) => {
            let node = pool.calc_expr(id).clone().non_negative();
            LengthPct::Expr(pool.intern_calc_expr(node))
        }
        other => other,
    }
}
fn radial_extent(token: &str) -> Option<RadialExtent> {
    Some(match RaySize::parse(token)? {
        RaySize::ClosestSide => RadialExtent::ClosestSide,
        RaySize::ClosestCorner => RadialExtent::ClosestCorner,
        RaySize::FarthestSide => RadialExtent::FarthestSide,
        RaySize::FarthestCorner => RadialExtent::FarthestCorner,
        RaySize::Sides => return None,
    })
}
#[cold]
#[inline(never)]
pub(crate) fn parse_radial_shape(tokens: &[&str], env: &Env, pool: &mut StylePool) -> RadialShape {
    let (mut circle, mut extent, mut sizes) = (false, None, Vec::new());
    for &t in tokens {
        if is_shape(t) {
            circle = crate::ascii::eq_ci(t, "circle");
        } else if is_extent(t) {
            extent = Some(t);
        } else if let Some(lp) = length(t, env, pool) {
            sizes.push(clamp_radial_lp(lp, pool));
        }
    }
    match sizes.as_slice() {
        [radius] => RadialShape::Circle(*radius),
        [rx, ry] => RadialShape::Ellipse(*rx, *ry),
        _ => RadialShape::Extent {
            circle,
            extent: extent
                .and_then(radial_extent)
                .unwrap_or(RadialExtent::FarthestCorner),
        },
    }
}
pub(crate) fn write_radial_shape(shape: RadialShape, pool: &StylePool, out: &mut String) {
    match shape {
        RadialShape::Circle(radius) => write_length(pool, radius, out),
        RadialShape::Ellipse(rx, ry) => {
            write_length(pool, rx, out);
            out.push(' ');
            write_length(pool, ry, out);
        }
        RadialShape::Extent { circle, extent } => {
            if circle {
                out.push_str("circle");
            }
            if extent != RadialExtent::FarthestCorner {
                if circle {
                    out.push(' ');
                }
                out.push_str(extent.as_str());
            }
        }
    }
}
#[cold]
#[inline(never)]
pub(crate) fn format_ending_shape(tokens: &[&str], env: &Env, pool: &mut StylePool) -> String {
    let shape = parse_radial_shape(tokens, env, pool);
    let mut out = String::new();
    write_radial_shape(shape, pool, &mut out);
    out
}
#[derive(Clone, Copy)]
enum PosVal {
    Center,
    Len(LengthPct),
    Side(bool, Option<LengthPct>),
}
fn side_end(token: &str, horizontal: bool) -> Option<bool> {
    match side_dir(token)? {
        SideDir::Left if horizontal => Some(false),
        SideDir::Right if horizontal => Some(true),
        SideDir::Top if !horizontal => Some(false),
        SideDir::Bottom if !horizontal => Some(true),
        _ => None,
    }
}
fn take_lp(tokens: &[&str], i: &mut usize, env: &Env, pool: &mut StylePool) -> Option<LengthPct> {
    let value = length(tokens.get(*i)?, env, pool)?;
    *i += 1;
    Some(value)
}
fn parse_side_val(
    tokens: &[&str],
    i: &mut usize,
    env: &Env,
    horizontal: bool,
    pool: &mut StylePool,
) -> Option<PosVal> {
    let end = side_end(tokens.get(*i)?, horizontal)?;
    *i += 1;
    Some(PosVal::Side(end, take_lp(tokens, i, env, pool)))
}
fn parse_pos_val(
    tokens: &[&str],
    i: &mut usize,
    env: &Env,
    horizontal: bool,
    pool: &mut StylePool,
) -> Option<PosVal> {
    let token = *tokens.get(*i)?;
    if crate::ascii::eq_ci(token, "center") {
        *i += 1;
        return Some(PosVal::Center);
    }
    if let Some(value) = length(token, env, pool) {
        *i += 1;
        return Some(PosVal::Len(value));
    }
    parse_side_val(tokens, i, env, horizontal, pool)
}
fn hundred_minus(value: LengthPct, pool: &mut StylePool) -> LengthPct {
    match value {
        LengthPct::Px(px) => LengthPct::Calc {
            px: -px,
            pct: 100.0,
        },
        LengthPct::Pct(pct) => LengthPct::Pct(100.0 - pct),
        LengthPct::Calc { px, pct } => {
            let (px, pct) = (-px, 100.0 - pct);
            if pct == 0.0 {
                LengthPct::Px(px)
            } else if px == 0.0 {
                LengthPct::Pct(pct)
            } else {
                LengthPct::Calc { px, pct }
            }
        }
        LengthPct::Expr(id) => {
            let child = pool.calc_expr(id).clone();
            let node = CalcNode::Sum(vec![
                CalcNode::Linear {
                    px: 0.0,
                    pct: 100.0,
                },
                CalcNode::Scale {
                    factor: -1.0,
                    child: Box::new(child),
                },
            ]);
            LengthPct::Expr(pool.intern_calc_expr(node))
        }
    }
}
fn pos_val_axis(value: PosVal, pool: &mut StylePool) -> LengthPct {
    match value {
        PosVal::Center => LengthPct::Pct(50.0),
        PosVal::Len(v) => v,
        PosVal::Side(false, None) => LengthPct::Pct(0.0),
        PosVal::Side(true, None) => LengthPct::Pct(100.0),
        PosVal::Side(false, Some(v)) => v,
        PosVal::Side(true, Some(v)) => hundred_minus(v, pool),
    }
}
/// One computed axis pair of a gradient `at` position, as `background-position` computes it.
#[cold]
#[inline(never)]
pub(crate) fn position_pair(
    tokens: &[&str],
    env: &Env,
    pool: &mut StylePool,
) -> Option<(LengthPct, LengthPct)> {
    let mut i = 0usize;
    let (x, y) = match parse_pos_val(tokens, &mut i, env, true, pool) {
        Some(PosVal::Center) => {
            let save = i;
            if let Some(second) = parse_pos_val(tokens, &mut i, env, false, pool) {
                (PosVal::Center, second)
            } else {
                i = save;
                (
                    parse_pos_val(tokens, &mut i, env, true, pool).unwrap_or(PosVal::Center),
                    PosVal::Center,
                )
            }
        }
        Some(PosVal::Side(end, offset)) => {
            let save = i;
            if tok_is(tokens, i, "center") {
                i += 1;
                (PosVal::Side(end, offset), PosVal::Center)
            } else if let Some(y_side) = parse_side_val(tokens, &mut i, env, false, pool) {
                (PosVal::Side(end, offset), y_side)
            } else {
                i = save;
                (
                    PosVal::Side(end, None),
                    offset.map_or(PosVal::Center, PosVal::Len),
                )
            }
        }
        Some(PosVal::Len(value)) => {
            let save = i;
            if let Some(y_side) = parse_side_val(tokens, &mut i, env, false, pool) {
                (PosVal::Len(value), y_side)
            } else {
                i = save;
                if let Some(y) = take_lp(tokens, &mut i, env, pool) {
                    (PosVal::Len(value), PosVal::Len(y))
                } else {
                    if tok_is(tokens, i, "center") {
                        i += 1;
                    }
                    (PosVal::Len(value), PosVal::Center)
                }
            }
        }
        None => {
            i = 0;
            let y_end = side_end(tokens.first()?, false)?;
            i += 1;
            let save = i;
            let y_lp = take_lp(tokens, &mut i, env, pool);
            if let Some(x_end) = tokens.get(i).and_then(|t| side_end(t, true)) {
                i += 1;
                (
                    PosVal::Side(x_end, take_lp(tokens, &mut i, env, pool)),
                    PosVal::Side(y_end, y_lp),
                )
            } else if tok_is(tokens, i, "center") {
                i += 1;
                (PosVal::Center, PosVal::Side(y_end, y_lp))
            } else {
                i = save;
                (PosVal::Center, PosVal::Side(y_end, None))
            }
        }
    };
    (i == tokens.len()).then_some((pos_val_axis(x, pool), pos_val_axis(y, pool)))
}
pub(crate) fn write_gradient_position(
    position: Option<(LengthPct, LengthPct)>,
    pool: &StylePool,
    out: &mut String,
) {
    let Some(position) = position else {
        return;
    };
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str("at ");
    write_position(pool, position, out);
}
fn is_extent(token: &str) -> bool {
    matches!(
        RaySize::parse(token),
        Some(
            RaySize::ClosestSide
                | RaySize::ClosestCorner
                | RaySize::FarthestSide
                | RaySize::FarthestCorner
        )
    )
}
fn nonneg_lp(token: &str, env: &Env, pool: &mut StylePool) -> Option<LengthPct> {
    let value = length(token, env, pool)?;
    let negative = matches!(value, LengthPct::Px(v) | LengthPct::Pct(v) if v < 0.0);
    (!negative || token.contains('(')).then_some(value)
}
fn tok_at<'a>(tokens: &[&'a str], i: usize) -> &'a str {
    tokens.get(i).copied().unwrap_or("")
}
fn is_shape(token: &str) -> bool {
    crate::ascii::eq_ci(token, "circle") || crate::ascii::eq_ci(token, "ellipse")
}
#[cold]
#[inline(never)]
fn ending_shape_end(
    tokens: &[&str],
    start: usize,
    env: &Env,
    pool: &mut StylePool,
) -> Option<usize> {
    let tok = *tokens.get(start)?;
    let mut i = start;
    if is_extent(tok) {
        i += 1;
        return Some(i + usize::from(is_shape(tok_at(tokens, i))));
    }
    if is_shape(tok) {
        i += 1;
        let next = tok_at(tokens, i);
        if is_extent(next) {
            return Some(i + 1);
        }
        if crate::ascii::eq_ci(tok, "circle") {
            return Some(
                i + usize::from(
                    parse_px_nonneg_at_depth(next, env.0, env.2, usize::from(env.3)).is_some(),
                ),
            );
        }
        if i + 1 < tokens.len()
            && nonneg_lp(next, env, pool).is_some()
            && nonneg_lp(tok_at(tokens, i + 1), env, pool).is_some()
        {
            return Some(i + 2);
        }
        return Some(i);
    }
    if parse_px_nonneg_at_depth(tok, env.0, env.2, usize::from(env.3)).is_some() {
        i += 1;
        let next = tok_at(tokens, i);
        if nonneg_lp(next, env, pool).is_some() {
            i += 1;
            return Some(i + usize::from(crate::ascii::eq_ci(tok_at(tokens, i), "ellipse")));
        }
        if crate::ascii::eq_ci(next, "ellipse")
            && tokens
                .get(i + 1)
                .is_some_and(|t| nonneg_lp(t, env, pool).is_some())
        {
            return Some(i + 2);
        }
        return Some(i + usize::from(crate::ascii::eq_ci(next, "circle")));
    }
    if !matches!(nonneg_lp(tok, env, pool), Some(LengthPct::Pct(_))) {
        return None;
    }
    i += 1;
    let y = *tokens.get(i)?;
    if nonneg_lp(y, env, pool).is_some() {
        i += 1;
        return Some(i + usize::from(crate::ascii::eq_ci(tok_at(tokens, i), "ellipse")));
    }
    if crate::ascii::eq_ci(y, "ellipse") {
        nonneg_lp(tokens.get(i + 1)?, env, pool)?;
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
#[inline(never)]
fn pos_kind(token: &str, env: &Env) -> PosKind {
    if crate::ascii::eq_ci(token, "center") {
        return PosKind::Center;
    }
    if is_length_token(token, env) {
        return PosKind::Len;
    }
    if is_horiz(token) {
        return PosKind::HSide;
    }
    if is_vert(token) {
        return PosKind::VSide;
    }
    PosKind::Other
}
fn tok_is(tokens: &[&str], i: usize, kw: &str) -> bool {
    tokens.get(i).is_some_and(|t| crate::ascii::eq_ci(t, kw))
}
fn tok_kind(tokens: &[&str], i: usize, env: &Env) -> PosKind {
    tokens.get(i).map_or(PosKind::Other, |t| pos_kind(t, env))
}
#[inline(never)]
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
    if tok_kind(tokens, *i, env) == PosKind::Len {
        *i += 1;
        return Some(2);
    }
    Some(1)
}
#[cold]
#[inline(never)]
fn position_counts(tokens: &[&str], i: &mut usize, env: &Env) -> Option<(u8, u8)> {
    let start = *i;
    let kind = pos_kind(tokens.get(start)?, env);
    if let Some(xc) = pos_component(tokens, i, PosKind::HSide, env) {
        if kind == PosKind::Center {
            if let Some(yc) = pos_component(tokens, i, PosKind::VSide, env) {
                return Some((xc, yc));
            }
            if let Some(x2) = pos_component(tokens, i, PosKind::HSide, env) {
                return Some((x2, 1));
            }
            return Some((xc, 1));
        }
        if kind == PosKind::HSide {
            if tok_is(tokens, *i, "center") {
                *i += 1;
                return Some((xc, 1));
            }
            if let Some(yc) = pos_component(tokens, i, PosKind::VSide, env) {
                return Some((xc, yc));
            }
            return Some((1, 1));
        }
        if let Some(yc) = pos_component(tokens, i, PosKind::VSide, env) {
            return Some((xc, yc));
        }
        if tok_is(tokens, *i, "center") || tok_kind(tokens, *i, env) == PosKind::Len {
            *i += 1;
        }
        return Some((xc, 1));
    }
    if kind != PosKind::VSide {
        return None;
    }
    *i = start + 1;
    let yc = if tok_kind(tokens, *i, env) == PosKind::Len {
        *i += 1;
        2
    } else {
        1
    };
    if tok_is(tokens, *i, "center") {
        *i += 1;
        return Some((1, yc));
    }
    if let Some(xc) = pos_component(tokens, i, PosKind::HSide, env) {
        return Some((xc, yc));
    }
    *i = start + 1;
    Some((1, 1))
}
fn at_position_end(tokens: &[&str], start: usize, env: &Env) -> Option<usize> {
    if !crate::ascii::eq_ci(tokens.get(start)?, "at") {
        return None;
    }
    let mut i = start + 1;
    let counts = position_counts(tokens, &mut i, env)?;
    (counts.0 == counts.1).then_some(i)
}
fn unary_filter(op: &FilterOp) -> Option<(&'static FilterSpec, f32)> {
    let (index, value) = match op {
        FilterOp::Blur(v) => (0, *v),
        FilterOp::Brightness(v) => (1, *v),
        FilterOp::Contrast(v) => (2, *v),
        FilterOp::Saturate(v) => (3, *v),
        FilterOp::Grayscale(v) => (4, *v),
        FilterOp::Invert(v) => (5, *v),
        FilterOp::Opacity(v) => (6, *v),
        FilterOp::Sepia(v) => (7, *v),
        FilterOp::HueRotate(v) => (8, *v),
        FilterOp::DropShadow { .. } | FilterOp::Url(_) => return None,
    };
    Some((FILTER_SPECS.get(index)?, value))
}
pub fn write_filter_list(filters: &[FilterOp], current: ColorRef, pool: &StylePool) -> String {
    if filters.is_empty() {
        return "none".to_owned();
    }
    let mut out = String::new();
    for (index, op) in filters.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        match op {
            FilterOp::DropShadow {
                offset_x,
                offset_y,
                blur,
                color,
            } => {
                out.push_str("drop-shadow(");
                let color = if color.is_current() { current } else { *color };
                pool.write_color(color, &mut out);
                for value in [*offset_x, *offset_y, *blur] {
                    out.push(' ');
                    push_num(&mut out, value);
                    out.push_str("px");
                }
                out.push(')');
            }
            FilterOp::Url(url) => push_url(&mut out, url),
            _ => {
                if let Some((spec, value)) = unary_filter(op) {
                    push_fn(&mut out, spec.name, value, spec.suffix);
                }
            }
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
            &mut StylePool::new(),
        )
    }

    fn images(input: &str) -> Option<Vec<BgImage>> {
        parse_background_images(
            input,
            &EvalContext::default(),
            false,
            &StyleLimits::default(),
            &mut StylePool::new(),
        )
    }

    #[test]
    fn gradients_reject_conic_lengths_and_keep_one_stop() {
        assert_eq!(images("conic-gradient(red 10px, blue 20px)"), None);
        assert!(images("linear-gradient(red)").is_some());
        assert!(images("linear-gradient(red min(10px, 50%), blue)").is_some());
        assert!(images("radial-gradient(circle at min(10px, 50%) 20px, red, blue)").is_some());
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
                ColorRef::BLACK,
                &StylePool::new()
            ),
            "url(\"#a\") brightness(0.5)"
        );
    }

    #[test]
    fn filter_factors_resolve_sign_inside_calc() {
        let ctx = EvalContext {
            container_width: 100.0,
            ..EvalContext::default()
        };
        let limits = StyleLimits::default();
        for (input, expected) in [
            (
                "brightness(calc(100% + (sign(2cqw - 10px) * 50%)))",
                Some(FilterOp::Brightness(0.5)),
            ),
            (
                "contrast(calc(100% + (sign(2cqw - 10px) * 50%)))",
                Some(FilterOp::Contrast(0.5)),
            ),
            (
                "grayscale(calc(100% + (sign(2cqw - 10px) * 50%)))",
                Some(FilterOp::Grayscale(0.5)),
            ),
            (
                "invert(calc(100% + (sign(2cqw - 10px) * 50%)))",
                Some(FilterOp::Invert(0.5)),
            ),
            (
                "opacity(calc(100% + (sign(2cqw - 10px) * 50%)))",
                Some(FilterOp::Opacity(0.5)),
            ),
            (
                "saturate(calc(100% + (sign(2cqw - 10px) * 50%)))",
                Some(FilterOp::Saturate(0.5)),
            ),
            (
                "sepia(calc(100% + (sign(2cqw - 10px) * 50%)))",
                Some(FilterOp::Sepia(0.5)),
            ),
            (
                "brightness(calc(100% + (50% * sign(2cqw - 10px))))",
                Some(FilterOp::Brightness(0.5)),
            ),
            (
                "grayscale(calc(101% * sign(1em - 1px)))",
                Some(FilterOp::Grayscale(1.0)),
            ),
            ("brightness(calc(100% + sign(10px)))", None),
        ] {
            let got = parse_filter_list(input, &ctx, false, &limits, &mut StylePool::new()).map(
                |mut ops| {
                    assert_eq!(ops.len(), 1, "{input}");
                    ops.remove(0)
                },
            );
            assert_eq!(got, expected, "{input}");
        }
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
    fn bg_layer_depth_reaches_calc_parser() {
        let mut s = format!("linear-gradient(red calc({}1px), blue)", "+".repeat(120));
        for _ in 0..120 {
            s = format!("light-dark(none, {s})");
        }
        assert_eq!(images(&s), None);
        assert!(images("light-dark(none, linear-gradient(red calc(10px + 5%), blue))").is_some());
    }

    #[test]
    fn accepts_stops_above_the_old_cap() {
        let count = 257;
        let stops = ["red"; 257].join(", ");
        let mut input = String::from("linear-gradient(");
        input.push_str(&stops);
        input.push(')');
        let images = images(&input).expect("gradient with many stops");
        let BgImage::LinearGradient { stops, .. } = &images[0] else {
            panic!("expected a linear gradient");
        };
        assert_eq!(stops.len(), count);
    }

    #[test]
    fn paint_raw_keeps_a_trailing_escaped_space() {
        let kept = images("paint(foo, x\\ )").unwrap();
        assert_eq!(kept, vec![BgImage::Raw("paint(foo, x\\ )".to_string())]);
        let trimmed = images("paint(foo, x )").unwrap();
        assert_eq!(trimmed, vec![BgImage::Raw("paint(foo, x)".to_string())]);
    }

    #[test]
    fn raw_images_reject_unbalanced_brackets_and_nul() {
        for bad in [
            "paint(foo, [)",
            "paint(foo, ])",
            "paint(foo, {)",
            "paint(foo, })",
            "image-set(\"a.png\" calc(1dppx[))",
            "image-set(\"a.png\" calc(1dppx}))",
            "paint(foo, a\0b)",
            "image(\"a\0b\")",
            "image-set(\"a\0b\" 1x)",
        ] {
            assert_eq!(images(bad), None, "{bad}");
        }
        assert!(images("paint(foo, [1])").is_some());
        assert!(images("image-set(\"a.png\" 1x)").is_some());
    }

    #[test]
    fn gradient_stop_color_uses_element_context() {
        let limits = StyleLimits::default();
        let default_ctx = EvalContext::default();
        let large = EvalContext {
            font_size: 30.0,
            ..EvalContext::default()
        };
        let input = "linear-gradient(rgb(calc(sign(1em - 20px) * 255) 0 0), blue)";
        let cases = [
            (&large, input, Some([255, 0, 0, 255])),
            (&default_ctx, input, Some([0, 0, 0, 255])),
            (&large, "linear-gradient(red, blue)", Some([255, 0, 0, 255])),
        ];
        for (ctx, text, expected) in cases {
            let images =
                parse_background_images(text, ctx, false, &limits, &mut StylePool::new()).unwrap();
            let BgImage::LinearGradient { stops, .. } = &images[0] else {
                panic!("expected linear gradient: {text}");
            };
            let Some(GradientStop::Stop { color, .. }) = stops.first() else {
                panic!("expected stop: {text}");
            };
            assert_eq!((*color).map(Color::to_rgba8), expected, "{text}");
        }
    }

    #[test]
    fn background_images_accept_deep_light_dark_and_reject_nested_image_set() {
        let nested = "image-set(light-dark(image-set(url(a) 1x), none) 1x)";
        assert!(images(nested).is_none());
        let mut deep = String::from("none");
        for _ in 0..40 {
            deep = format!("light-dark(none, {deep})");
        }
        let transparent = Some(vec![BgImage::Raw("image(rgba(0, 0, 0, 0))".to_owned())]);
        assert_eq!(images(&deep), transparent);
        assert_eq!(images("light-dark(none, none)"), transparent);
        assert_eq!(images("none"), Some(vec![BgImage::None]));
        assert_eq!(
            images("light-dark(url(a), none)"),
            Some(vec![BgImage::Url("a".to_owned())])
        );
        assert!(images("image-set(url(a) 1x)").is_some());
    }

    #[test]
    fn filter_and_background_lists_keep_items_above_the_old_cap() {
        let count = 16_385;
        let filters_input = vec!["blur(1px)"; count].join(" ");
        assert_eq!(filters(&filters_input).map(|v| v.len()), Some(count));
        let bgs_input = vec!["none"; count].join(",");
        assert_eq!(images(&bgs_input).map(|v| v.len()), Some(count));
    }

    #[test]
    fn raw_images_reject_bad_strings_urls_and_unbalanced_text() {
        for bad in [
            "image(\"a\\\"\n)",
            "image(\"a\\\")",
            "image-set(\"a\\\" 1x)",
            "image-set(paint(foo, \"\n) 1x)",
            "paint(foo, \"bar)",
            "paint(foo, url(a b))",
            "paint(foo, x) } .b { color: red ()",
        ] {
            assert_eq!(images(bad), None, "{bad}");
        }
        // Complete raw images keep their text.
        assert_eq!(
            images("image(\"a\")"),
            Some(vec![BgImage::Raw("image(\"a\")".into())])
        );
        let red =
            crate::computed::serialize::fmt_color(crate::computed::Rgba8::rgba(255, 0, 0, 255));
        assert_eq!(
            images("image(rgb(255, 0, 0))"),
            Some(vec![BgImage::Raw(format!("image({red})"))])
        );
        assert_eq!(
            images("image(currentcolor)"),
            Some(vec![BgImage::Raw("image(currentcolor)".into())])
        );
        assert_eq!(
            images("image-set(\"a\" 1x)"),
            Some(vec![BgImage::ImageSet(vec![ImageSetItem {
                image: BgImage::Url("a".into()),
                resolution: Some("1dppx".into()),
                type_fn: None,
            }])])
        );
        assert_eq!(
            images("paint(foo, x)"),
            Some(vec![BgImage::Raw("paint(foo, x)".into())])
        );
    }

    #[test]
    fn gradient_at_position_keeps_one_component_per_axis() {
        let pool = StylePool::new();
        let radial = images("radial-gradient(at left 10px top 20px, red, blue)").unwrap();
        let BgImage::RadialGradient {
            shape, position, ..
        } = &radial[0]
        else {
            panic!("expected radial gradient");
        };
        assert_eq!(*shape, RadialShape::default());
        assert_eq!(*position, Some((LengthPct::Px(10.0), LengthPct::Px(20.0))));
        let mut prelude = String::new();
        write_radial_shape(*shape, &pool, &mut prelude);
        write_gradient_position(*position, &pool, &mut prelude);
        assert_eq!(prelude, "at 10px 20px");
        let again = images(&format!("radial-gradient({prelude}, red, blue)")).unwrap();
        assert_eq!(again[0], radial[0]);
        let conic =
            images("conic-gradient(from 45deg at right 30% bottom 10px, red, blue)").unwrap();
        let BgImage::ConicGradient { position, .. } = &conic[0] else {
            panic!("expected conic gradient");
        };
        assert_eq!(
            *position,
            Some((
                LengthPct::Pct(70.0),
                LengthPct::Calc {
                    px: -10.0,
                    pct: 100.0
                }
            ))
        );
        let mut pos = String::new();
        write_gradient_position(*position, &pool, &mut pos);
        assert_eq!(pos, "at 70% calc(100% - 10px)");
        let centered = images("radial-gradient(at center, red, blue)").unwrap();
        let BgImage::RadialGradient { position, .. } = &centered[0] else {
            panic!("expected radial gradient");
        };
        assert_eq!(*position, None);
        let mut centered_head = String::new();
        write_gradient_position(*position, &pool, &mut centered_head);
        assert_eq!(centered_head, "");
    }

    #[test]
    fn filter_url_serialization_escapes_css_string_controls() {
        let out = write_filter_list(
            &[FilterOp::Url("x\\\n); } .b { color: red }".into())],
            ColorRef::BLACK,
            &StylePool::new(),
        );
        assert!(!out.contains('\n'));
        let plain = write_filter_list(
            &[FilterOp::Url("#a".into())],
            ColorRef::BLACK,
            &StylePool::new(),
        );
        assert_eq!(plain, "url(\"#a\")");
    }
}
