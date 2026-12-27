// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parsers and writers for CSS filter lists and background images.

use super::serialize::push_color;
use super::shapes::{
    function, parse_angle_deg, parse_px_length, parse_px_nonneg, parse_url, single_arg,
    split_tokens, Sep,
};
use crate::computed::types::{canon_f32, LengthPct, Rgba8};
use crate::limits::StyleLimits;
use crate::values::calc::{
    eval_number_or_percentage, parse_length_or_pct, strip_prefix_ci, EvalContext, ResolvedLengthPct,
};
use crate::values::color::serialize::push_f32_css;
use crate::values::color::{
    parse_color, parse_specified_color, Color, ColorSpace, ColorValue, SpecifiedColor,
};

#[rustfmt::skip] const MAX_GRADIENT_STOPS: usize = 256;
#[rustfmt::skip]
fn wrapped(prefix: &str, body: &str, suffix: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + body.len() + suffix.len());
    out.push_str(prefix); out.push_str(body); out.push_str(suffix); out
}
#[rustfmt::skip] struct Env<'a>(&'a EvalContext, bool, &'a StyleLimits);
#[rustfmt::skip]
#[derive(Clone, Debug, PartialEq)]
pub enum FilterOp {
    Blur(f32), Brightness(f32), Contrast(f32), Grayscale(f32), HueRotate(f32),
    Invert(f32), Opacity(f32), Saturate(f32), Sepia(f32),
    DropShadow { offset_x: f32, offset_y: f32, blur: f32, color: Option<Rgba8> }, Url(String),
}
#[rustfmt::skip]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StopPos { Lp(LengthPct), Angle(f32) }
#[rustfmt::skip]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientStop { Stop { color: Option<Color>, position: Option<StopPos> }, Hint(StopPos) }
#[rustfmt::skip]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SideDir { Top, Right, Bottom, Left, RightTop, RightBottom, LeftBottom, LeftTop }
#[rustfmt::skip]
impl SideDir {
    fn name(self) -> &'static str {
        match self {
            Self::Top => "to top", Self::Right => "to right", Self::Bottom => "to bottom", Self::Left => "to left",
            Self::RightTop => "to right top", Self::RightBottom => "to right bottom",
            Self::LeftBottom => "to left bottom", Self::LeftTop => "to left top",
        }
    }
}
#[rustfmt::skip]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineDir { Angle(f32), Side(SideDir) }
#[rustfmt::skip]
impl LineDir {
    pub fn is_default(self) -> bool { matches!(self, Self::Angle(angle) if angle == 180.0) || self == Self::Side(SideDir::Bottom) }
    pub fn write(self, out: &mut String) {
        match self {
            Self::Angle(angle) => { push_f32_css(out, canon_f32(angle)); out.push_str("deg"); }
            Self::Side(side) => out.push_str(side.name()),
        }
    }
}
#[rustfmt::skip]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HueMethod { Shorter, Longer, Increasing, Decreasing, Specified }
#[rustfmt::skip]
const HUE_METHODS: [(&str, HueMethod); 5] = [
    ("shorter", HueMethod::Shorter), ("longer", HueMethod::Longer), ("increasing", HueMethod::Increasing),
    ("decreasing", HueMethod::Decreasing), ("specified", HueMethod::Specified),
];
#[rustfmt::skip]
impl HueMethod {
    fn parse(s: &str) -> Option<Self> { HUE_METHODS.iter().find(|(name, _)| crate::ascii::eq_ci(s, name)).map(|(_, method)| *method) }
    fn name(self) -> &'static str { HUE_METHODS.iter().find(|(_, method)| *method == self).map_or("", |(name, _)| *name) }
}
#[rustfmt::skip]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InterpMethod { pub space: ColorSpace, pub hue: HueMethod }
#[rustfmt::skip]
impl InterpMethod {
    pub fn default_for(stops: &[GradientStop]) -> Self {
        let modern = stops.iter().any(|stop| match stop { GradientStop::Stop { color: Some(color), .. } => !color.is_legacy_syntax(), _ => false });
        let space = if modern { ColorSpace::Oklab } else { ColorSpace::Srgb };
        Self { space, hue: HueMethod::Shorter }
    }
    pub fn write(&self, out: &mut String) {
        out.push_str("in "); out.push_str(self.space.name());
        if self.hue != HueMethod::Shorter { out.push(' '); out.push_str(self.hue.name()); out.push_str(" hue"); }
    }
}
#[rustfmt::skip]
pub(crate) fn write_stop_color(color: Option<Color>, current: Option<Rgba8>, out: &mut String) {
    match color.or_else(|| current.map(rgba_to_color)) { Some(color) => color.write(out), None => out.push_str("currentcolor") }
}
#[rustfmt::skip] fn rgba_to_color(color: Rgba8) -> Color { let [r, g, b, a] = color.0; Color::srgb_legacy(r, g, b, f32::from(a) / 255.0) }
#[rustfmt::skip] fn rgba8_opt(value: ColorValue) -> Option<Rgba8> { match value { ColorValue::Rgba(channels) => Some(Rgba8(channels)), _ => None } }

#[rustfmt::skip]
#[derive(Clone, Debug, PartialEq)]
pub enum BgImage {
    None, Url(String), Raw(String),
    LinearGradient { dir: LineDir, stops: Vec<GradientStop>, repeating: bool, interp: InterpMethod },
    RadialGradient { prelude: String, stops: Vec<GradientStop>, repeating: bool, interp: InterpMethod },
    ConicGradient { from_deg: f32, pos: String, stops: Vec<GradientStop>, repeating: bool, interp: InterpMethod },
}
#[rustfmt::skip] #[cold] #[inline(never)]
pub fn parse_filter_list(input: &str, ctx: &EvalContext, dark_mode: bool, limits: &StyleLimits) -> Option<Vec<FilterOp>> {
    let trimmed = input.trim_ascii();
    (!trimmed.is_empty()).then_some(())?;
    if crate::ascii::eq_ci(trimmed, "none") { return Some(Vec::new()); }
    let env = Env(ctx, dark_mode, limits);
    let mut ops = Vec::new();
    for token in split_tokens(trimmed, Sep::Whitespace, limits, false)? {
        if let Some(url) = parse_url(token) { ops.push(FilterOp::Url(url)); }
        else { ops.push(filter_token(token, &env)?); }
    }
    Some(ops)
}
#[rustfmt::skip] #[derive(Clone, Copy)] enum FilterMode { Length, Factor(bool), Angle, Shadow }
#[rustfmt::skip] struct FilterSpec { name: &'static str, mode: FilterMode, suffix: &'static str, make: Option<fn(f32) -> FilterOp> }
#[rustfmt::skip]
static FILTER_SPECS: [FilterSpec; 10] = [
    FilterSpec { name: "blur", mode: FilterMode::Length, suffix: "px", make: Some(FilterOp::Blur) },
    FilterSpec { name: "brightness", mode: FilterMode::Factor(false), suffix: "", make: Some(FilterOp::Brightness) },
    FilterSpec { name: "contrast", mode: FilterMode::Factor(false), suffix: "", make: Some(FilterOp::Contrast) },
    FilterSpec { name: "saturate", mode: FilterMode::Factor(false), suffix: "", make: Some(FilterOp::Saturate) },
    FilterSpec { name: "grayscale", mode: FilterMode::Factor(true), suffix: "", make: Some(FilterOp::Grayscale) },
    FilterSpec { name: "invert", mode: FilterMode::Factor(true), suffix: "", make: Some(FilterOp::Invert) },
    FilterSpec { name: "opacity", mode: FilterMode::Factor(true), suffix: "", make: Some(FilterOp::Opacity) },
    FilterSpec { name: "sepia", mode: FilterMode::Factor(true), suffix: "", make: Some(FilterOp::Sepia) },
    FilterSpec { name: "hue-rotate", mode: FilterMode::Angle, suffix: "deg", make: Some(FilterOp::HueRotate) },
    FilterSpec { name: "drop-shadow", mode: FilterMode::Shadow, suffix: "", make: None },
];
#[rustfmt::skip] #[cold] #[inline(never)]
fn filter_token(token: &str, env: &Env) -> Option<FilterOp> {
    let (name, args) = function(token)?;
    let spec = FILTER_SPECS.iter().find(|spec| crate::ascii::eq_ci(name, spec.name))?;
    let empty = args.trim_ascii().is_empty();
    let value = match spec.mode {
        FilterMode::Length => if empty { 0.0 } else { parse_px_nonneg(single_arg(args)?, env.0, env.2)? },
        FilterMode::Factor(zero_to_one) => factor(args, env, empty, zero_to_one)?,
        FilterMode::Angle => if empty { 0.0 } else { parse_angle_deg(single_arg(args)?, env.0, env.2)? },
        FilterMode::Shadow => return drop_shadow(args, env),
    };
    Some((spec.make?)(value))
}
#[rustfmt::skip]
fn number_or_percentage(token: &str, env: &Env) -> Option<f32> {
    let narrowed = eval_number_or_percentage(token.trim_ascii(), env.0, env.2)? as f32;
    narrowed.is_finite().then_some(narrowed)
}
#[rustfmt::skip]
fn factor(args: &str, env: &Env, empty: bool, zero_to_one: bool) -> Option<f32> {
    if empty { return Some(1.0); }
    let token = single_arg(args)?;
    let value = number_or_percentage(token, env)?;
    if value < 0.0 && !token.contains('(') { return None; }
    Some(if zero_to_one { value.clamp(0.0, 1.0) } else { value.max(0.0) })
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn drop_shadow(args: &str, env: &Env) -> Option<FilterOp> {
    let tokens = split_tokens(args, Sep::Whitespace, env.2, false)?;
    if tokens.is_empty() { return None; }
    let color_of = |tok: &str| parse_color(tok, env.1).map(rgba8_opt);
    let (mut idx, mut color, mut color_set) = (0usize, None, false);
    if let Some(c) = tokens.first().and_then(|tok| color_of(tok)) { color = c; color_set = true; idx = 1; }
    let offset_x = parse_px_length(tokens.get(idx)?, env.0, env.2)?;
    let offset_y = parse_px_length(tokens.get(idx + 1)?, env.0, env.2)?;
    idx += 2;
    let mut blur = 0.0;
    if let Some(value) = tokens.get(idx).and_then(|t| parse_px_nonneg(t, env.0, env.2)) { blur = value; idx += 1; }
    if !color_set && idx < tokens.len() { if let Some(c) = tokens.get(idx).and_then(|tok| color_of(tok)) { color = c; idx += 1; } }
    (idx == tokens.len()).then_some(FilterOp::DropShadow { offset_x, offset_y, blur, color })
}
#[rustfmt::skip]
fn length(token: &str, env: &Env) -> Option<LengthPct> {
    let s = token.trim_ascii();
    if s == "0" || s == "-0" { return Some(LengthPct::Px(0.0)); }
    Some(match parse_length_or_pct(s, env.0, env.2)? {
        ResolvedLengthPct::Px(px) => LengthPct::Px(px),
        ResolvedLengthPct::Pct(pct) => LengthPct::Pct(pct),
        ResolvedLengthPct::Calc { px, pct } => LengthPct::Calc { px, pct },
    })
}
#[rustfmt::skip] #[cold] #[inline(never)]
pub fn parse_background_images(input: &str, ctx: &EvalContext, dark_mode: bool, limits: &StyleLimits) -> Option<Vec<BgImage>> {
    let trimmed = input.trim_ascii();
    (!trimmed.is_empty()).then_some(())?;
    let env = Env(ctx, dark_mode, limits);
    let mut images = Vec::new();
    for layer in split_tokens(trimmed, Sep::Comma, limits, false)? { images.push(bg_layer(layer, &env)?); }
    Some(images)
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn bg_layer(layer: &str, env: &Env) -> Option<BgImage> {
    let s = layer.trim_ascii();
    if crate::ascii::eq_ci(s, "none") { return Some(BgImage::None); }
    if let Some(url) = parse_url(s) { return Some(BgImage::Url(url)); }
    let (name, args) = function(s)?;
    if crate::ascii::eq_ci(name, "paint") {
        let first = args.split(',').next()?.trim_ascii();
        let valid = !first.is_empty() && first.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) && first.bytes().next().is_some_and(|b| !b.is_ascii_digit());
        if valid { return Some(BgImage::Raw(wrapped("paint(", args.trim_ascii(), ")"))); }
        return None;
    }
    if crate::ascii::eq_ci(name, "light-dark") {
        let parts = split_tokens(args, Sep::Comma, env.2, false)?;
        if parts.len() != 2 { return None; }
        let [a, b] = parts.as_slice() else { return None; };
        let a = bg_layer(a, env)?;
        let _b = bg_layer(b, env)?;
        return Some(if env.1 { _b } else { a });
    }
    if crate::ascii::eq_ci(name, "image-set") || crate::ascii::eq_ci(name, "-webkit-image-set") { return parse_image_set(args, env); }
    if crate::ascii::eq_ci(name, "image") { return parse_image_fn(args, env); }
    let (repeating, base) = match strip_prefix_ci(name, "repeating-") { Some(rest) => (true, rest), None => (false, name) };
    gradient(base, args, repeating, env)
}
#[rustfmt::skip]
fn has_res_unit(s: &str) -> bool {
    ["dppx", "dpi", "dpcm"].iter().any(|u| s.contains(u)) || s.as_bytes().windows(2).any(|w| matches!(w, [a, b] if a.is_ascii_digit() && *b == b'x'))
}
#[rustfmt::skip] fn spaced_op(b: &[u8], i: usize) -> bool { i > 0 && b.get(i - 1) == Some(&b' ') && b.get(i + 1) == Some(&b' ') }
#[rustfmt::skip] #[cold] #[inline(never)]
fn is_calc_resolution(inner: &str) -> bool {
    if !has_res_unit(inner) { return false; }
    let b = inner.as_bytes();
    let (mut depth, mut start, mut i) = (0usize, 0usize, 0usize);
    while i < b.len() {
        let Some(&byte) = b.get(i) else { break; };
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'+' | b'-' if depth == 0 && spaced_op(b, i) => {
                let Some(p) = inner.get(start..i) else { return false; };
                let p = p.trim_ascii();
                if !p.is_empty() && !has_res_unit(p) { return false; }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let Some(tail) = inner.get(start..) else { return false; };
    let tail = tail.trim_ascii();
    tail.is_empty() || has_res_unit(tail)
}
#[rustfmt::skip]
fn is_resolution(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    if let Some(inner) = low.strip_prefix("calc(").and_then(|s| s.strip_suffix(')')) { return is_calc_resolution(inner); }
    ["dppx", "dpi", "dpcm", "x"].iter().any(|suf| low.strip_suffix(suf).and_then(|num| num.parse::<f32>().ok()).is_some_and(|v| v.is_finite() && v >= 0.0))
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn is_single_quoted_str(tok: &str) -> bool {
    let b = tok.as_bytes();
    let Some(&first) = b.first() else { return false; };
    if b.len() < 2 || (first != b'"' && first != b'\'') || b.last() != Some(&first) { return false; }
    let (q, mut i) = (first, 1);
    while i + 1 < b.len() {
        let Some(&byte) = b.get(i) else { break; };
        if byte == b'\\' && i + 2 < b.len() { i += 2; continue; }
        if byte == q { return false; }
        i += 1;
    }
    true
}
#[rustfmt::skip]
fn is_image_set_item_image(tok: &str, env: &Env) -> bool {
    if is_single_quoted_str(tok) || parse_url(tok).is_some() { return true; }
    if crate::ascii::eq_ci(tok, "none") { return false; }
    if let Some((n, _)) = function(tok) {
        if crate::ascii::eq_ci(n, "image-set") || crate::ascii::eq_ci(n, "-webkit-image-set") { return false; }
    }
    bg_layer(tok, env).is_some()
}
#[rustfmt::skip] fn is_type_fn(tok: &str) -> bool { function(tok).is_some_and(|(n, a)| crate::ascii::eq_ci(n, "type") && is_single_quoted_str(a.trim_ascii())) }
#[rustfmt::skip] #[cold] #[inline(never)]
fn parse_image_set(args: &str, env: &Env) -> Option<BgImage> {
    let items = split_tokens(args, Sep::Comma, env.2, false)?;
    if items.is_empty() { return None; }
    let mut out = String::with_capacity(args.len() + 16);
    out.push_str("image-set(");
    for (index, item) in items.iter().enumerate() {
        if index > 0 { out.push_str(", "); }
        let toks = split_tokens(item, Sep::Whitespace, env.2, false)?;
        let &first = toks.first()?;
        if toks.len() > 3 || !is_image_set_item_image(first, env) { return None; }
        if is_single_quoted_str(first) { out.push_str("url("); out.push_str(first); out.push(')'); }
        else { out.push_str(first); }
        let (mut has_res, mut has_type) = (false, false);
        for &tok in toks.get(1..).unwrap_or(&[]) {
            if !has_res && is_resolution(tok) { has_res = true; out.push(' '); out.push_str(&canon_resolution(tok)); }
            else if !has_type && is_type_fn(tok) { has_type = true; out.push(' '); out.push_str(tok); }
            else { return None; }
        }
    }
    out.push(')');
    Some(BgImage::Raw(out))
}
#[rustfmt::skip]
fn canon_resolution(tok: &str) -> String {
    let lower = tok.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix('x').filter(|_| !lower.ends_with("dppx")) { return wrapped("", num, "dppx"); }
    tok.to_owned()
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn parse_image_fn(args: &str, env: &Env) -> Option<BgImage> {
    let parts = split_tokens(args, Sep::Comma, env.2, false)?;
    if parts.is_empty() { return None; }
    for (idx, part) in parts.iter().enumerate() {
        let trimmed = part.trim_ascii();
        let is_last = idx + 1 == parts.len();
        let ok = is_single_quoted_str(trimmed) || parse_url(trimmed).is_some() || (is_last && parse_color(trimmed, env.1).is_some());
        if !ok { return None; }
    }
    if parts.len() == 1 {
        if let Some(ColorValue::Rgba(c)) = parse_color(parts.first()?.trim_ascii(), env.1) {
            let color = crate::computed::serialize::fmt_color(crate::computed::Rgba8(c));
            return Some(BgImage::Raw(wrapped("image(", &color, ")")));
        }
    }
    Some(BgImage::Raw(wrapped("image(", args.trim_ascii(), ")")))
}
#[rustfmt::skip] #[derive(Clone, Copy)] enum GradientKind { Linear, Radial, Conic }
#[rustfmt::skip] struct GradientHead { dir: LineDir, from_deg: f32, prelude: String }
#[rustfmt::skip] type PrefixFn = fn(&str, &Env) -> Option<(GradientHead, Option<InterpMethod>)>;
struct GradientSpec {
    name: &'static str,
    kind: GradientKind,
    default_dir: LineDir,
    prefix: PrefixFn,
}
#[rustfmt::skip]
static GRADIENT_SPECS: [GradientSpec; 3] = [
    GradientSpec { name: "linear-gradient", kind: GradientKind::Linear, default_dir: LineDir::Angle(180.0), prefix: linear_prefix },
    GradientSpec { name: "radial-gradient", kind: GradientKind::Radial, default_dir: LineDir::Angle(0.0), prefix: radial_prefix },
    GradientSpec { name: "conic-gradient", kind: GradientKind::Conic, default_dir: LineDir::Angle(0.0), prefix: conic_prefix },
];
#[rustfmt::skip] #[cold] #[inline(never)]
fn gradient(kind: &str, args: &str, repeating: bool, env: &Env) -> Option<BgImage> {
    let spec = GRADIENT_SPECS.iter().find(|spec| crate::ascii::eq_ci(kind, spec.name))?;
    let parts = split_tokens(args, Sep::Comma, env.2, true)?;
    let first = *parts.first()?;
    let (head, interp, rest) = match (spec.prefix)(first, env) {
        Some((head, interp)) => (head, interp, parts.get(1..)?),
        None => (GradientHead { dir: spec.default_dir, from_deg: 0.0, prelude: String::new() }, None, parts.as_slice()),
    };
    if rest.is_empty() || rest.len() > MAX_GRADIENT_STOPS { return None; }
    let conic = matches!(spec.kind, GradientKind::Conic);
    let stops = gradient_items(rest, conic, env)?;
    let interp = interp.unwrap_or_else(|| InterpMethod::default_for(&stops));
    let GradientHead { dir, from_deg, prelude } = head;
    Some(match spec.kind {
        GradientKind::Linear => BgImage::LinearGradient { dir, stops, repeating, interp },
        GradientKind::Radial => BgImage::RadialGradient { prelude, stops, repeating, interp },
        GradientKind::Conic => BgImage::ConicGradient { from_deg, pos: prelude, stops, repeating, interp },
    })
}

#[rustfmt::skip] #[cold] #[inline(never)]
fn gradient_items(parts: &[&str], conic: bool, env: &Env) -> Option<Vec<GradientStop>> {
    let mut items = Vec::new();
    let mut seen_stop = false;
    for part in parts {
        let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
        let first = *tokens.first()?;
        if seen_stop && tokens.len() == 1 {
            if let Some(position) = stop_position(first, conic, env) { items.push(GradientStop::Hint(position)); seen_stop = false; continue; }
        }
        let color = stop_color(first, env)?;
        let position = match tokens.len() {
            1 => None,
            2 => Some(stop_position(tokens.get(1).copied()?, conic, env)?),
            3 => {
                let first = stop_position(tokens.get(1).copied()?, conic, env)?;
                let second = stop_position(tokens.get(2).copied()?, conic, env)?;
                items.push(GradientStop::Stop { color, position: Some(first) });
                Some(second)
            }
            _ => return None,
        };
        items.push(GradientStop::Stop { color, position });
        seen_stop = true;
    }
    (seen_stop && !items.is_empty()).then_some(items)
}
#[rustfmt::skip]
fn stop_color(token: &str, env: &Env) -> Option<Option<Color>> {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    Some(match parse_specified_color(token, env.1, &eval, &limits)? {
        SpecifiedColor::Absolute(color) => Some(color),
        SpecifiedColor::CurrentColor | SpecifiedColor::System(_) => None,
        SpecifiedColor::Expr(expr) => Some(expr.resolve(Color::BLACK, &|_| Color::BLACK, &eval, &limits)),
    })
}
#[rustfmt::skip]
fn stop_position(token: &str, conic: bool, env: &Env) -> Option<StopPos> {
    if let Some(lp) = length(token, env) { return Some(StopPos::Lp(lp)); }
    if !conic { return None; }
    Some(StopPos::Angle(parse_angle_deg(token, env.0, env.2)?))
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn parse_interp(tokens: &[&str], idx: &mut usize) -> Option<InterpMethod> {
    if !crate::ascii::eq_ci(tokens.get(*idx)?, "in") { return None; }
    let space = ColorSpace::parse(tokens.get(*idx + 1)?)?;
    let mut next = *idx + 2;
    let mut hue = HueMethod::Shorter;
    if space.is_polar() {
        if let Some(method) = tokens.get(next).and_then(|t| HueMethod::parse(t)) {
            if tok_is(tokens, next + 1, "hue") { hue = method; next += 2; }
        }
    }
    *idx = next;
    Some(InterpMethod { space, hue })
}
#[rustfmt::skip]
fn interp_at(tokens: &[&str], idx: &mut usize) -> Option<InterpMethod> {
    let start = *idx;
    let result = parse_interp(tokens, idx);
    if result.is_none() { *idx = start; }
    result
}
#[rustfmt::skip]
fn finish_prefix(tokens: &[&str], mut idx: usize, mut interp: Option<InterpMethod>, has: bool, head: GradientHead) -> Option<(GradientHead, Option<InterpMethod>)> {
    if has && interp.is_none() { interp = interp_at(tokens, &mut idx); }
    (!tokens.is_empty() && idx == tokens.len()).then_some((head, interp))
}
#[rustfmt::skip]
fn append_at_position(tokens: &[&str], idx: &mut usize, env: &Env, prelude: &mut String) -> bool {
    let Some(next) = at_position_end(tokens, *idx, env) else { return false; };
    let Some(slice) = tokens.get(*idx + 1..next) else { return false; };
    let pos = format_at_position(slice, env);
    if !pos.is_empty() { if !prelude.is_empty() { prelude.push(' '); } prelude.push_str(&pos); }
    *idx = next;
    true
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn linear_prefix(part: &str, env: &Env) -> Option<(GradientHead, Option<InterpMethod>)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    let mut idx = 0usize;
    let interp = interp_at(&tokens, &mut idx);
    let mut dir = None;
    if idx < tokens.len() {
        if let Some((value, used)) = line_direction(tokens.get(idx..)?, env) { dir = Some(value); idx += used; }
    }
    let head = GradientHead { dir: dir.unwrap_or(LineDir::Angle(180.0)), from_deg: 0.0, prelude: String::new() };
    finish_prefix(&tokens, idx, interp, dir.is_some(), head)
}
#[rustfmt::skip] #[inline(never)]
fn line_direction(tokens: &[&str], env: &Env) -> Option<(LineDir, usize)> {
    let first = *tokens.first()?;
    if !crate::ascii::eq_ci(first, "to") { return Some((LineDir::Angle(parse_angle_deg(first, env.0, env.2)?), 1)); }
    let a = *tokens.get(1)?;
    let second = tokens.get(2).copied().filter(|token| is_side(token));
    if let Some(b) = second { return Some((LineDir::Side(corner_dir(a, b)?), 3)); }
    Some((LineDir::Side(side_dir(a)?), 2))
}
#[rustfmt::skip]
const SIDE_DIRS: [(&str, SideDir); 4] = [("top", SideDir::Top), ("right", SideDir::Right), ("bottom", SideDir::Bottom), ("left", SideDir::Left)];
#[rustfmt::skip] fn side_dir(token: &str) -> Option<SideDir> { SIDE_DIRS.iter().find(|(name, _)| crate::ascii::eq_ci(token, name)).map(|(_, dir)| *dir) }
#[rustfmt::skip] fn is_side(token: &str) -> bool { side_dir(token).is_some() }
#[rustfmt::skip] fn is_horiz(token: &str) -> bool { matches!(side_dir(token), Some(SideDir::Left | SideDir::Right)) }
#[rustfmt::skip] fn is_vert(token: &str) -> bool { matches!(side_dir(token), Some(SideDir::Top | SideDir::Bottom)) }
#[rustfmt::skip]
fn corner_dir(a: &str, b: &str) -> Option<SideDir> {
    Some(match (side_dir(a)?, side_dir(b)?) {
        (SideDir::Top, SideDir::Right) | (SideDir::Right, SideDir::Top) => SideDir::RightTop,
        (SideDir::Bottom, SideDir::Right) | (SideDir::Right, SideDir::Bottom) => SideDir::RightBottom,
        (SideDir::Bottom, SideDir::Left) | (SideDir::Left, SideDir::Bottom) => SideDir::LeftBottom,
        (SideDir::Top, SideDir::Left) | (SideDir::Left, SideDir::Top) => SideDir::LeftTop,
        _ => return None,
    })
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn radial_prefix(part: &str, env: &Env) -> Option<(GradientHead, Option<InterpMethod>)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    let mut idx = 0usize;
    let interp = interp_at(&tokens, &mut idx);
    let mut has = false;
    let mut prelude = String::new();
    if let Some(next) = ending_shape_end(&tokens, idx, env) { prelude = format_ending_shape(tokens.get(idx..next)?, env); idx = next; has = true; }
    has |= append_at_position(&tokens, &mut idx, env, &mut prelude);
    let head = GradientHead { dir: LineDir::Angle(0.0), from_deg: 0.0, prelude };
    finish_prefix(&tokens, idx, interp, has, head)
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn conic_prefix(part: &str, env: &Env) -> Option<(GradientHead, Option<InterpMethod>)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    let mut idx = 0usize;
    let interp = interp_at(&tokens, &mut idx);
    let mut has = false;
    let (mut from, mut pos) = (0.0, String::new());
    if tokens.get(idx).is_some_and(|t| crate::ascii::eq_ci(t, "from")) {
        from = parse_angle_deg(tokens.get(idx + 1)?, env.0, env.2)?;
        idx += 2; has = true;
    }
    has |= append_at_position(&tokens, &mut idx, env, &mut pos);
    let head = GradientHead { dir: LineDir::Angle(0.0), from_deg: from, prelude: pos };
    finish_prefix(&tokens, idx, interp, has, head)
}
#[rustfmt::skip] fn push_num(out: &mut String, value: f32) { push_f32_css(out, canon_f32(value)); }
#[rustfmt::skip]
fn push_fn(out: &mut String, name: &str, value: f32, suffix: &str) {
    out.push_str(name); out.push('('); push_num(out, value); out.push_str(suffix); out.push(')');
}
#[rustfmt::skip]
fn push_url(out: &mut String, url: &str) {
    out.push_str("url(\"");
    for ch in url.chars() { if ch == '\\' || ch == '"' { out.push('\\'); } out.push(ch); }
    out.push_str("\")");
}
#[rustfmt::skip]
fn push_resolved_lp(out: &mut String, lp: ResolvedLengthPct, clamp_nonneg: bool) {
    match lp {
        ResolvedLengthPct::Px(px) => { let v = if clamp_nonneg { px.max(0.0) } else { px }; push_num(out, v); out.push_str("px"); }
        ResolvedLengthPct::Pct(pct) => { let v = if clamp_nonneg { pct.max(0.0) } else { pct }; push_num(out, v); out.push('%'); }
        ResolvedLengthPct::Calc { px, pct } => {
            out.push_str("calc("); push_num(out, pct); out.push_str("% + "); push_num(out, px); out.push_str("px)");
        }
    }
}
#[rustfmt::skip]
fn fmt_resolved_lp(lp: ResolvedLengthPct, clamp_nonneg: bool) -> String {
    let mut out = String::new();
    push_resolved_lp(&mut out, lp, clamp_nonneg);
    out
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn format_ending_shape(tokens: &[&str], env: &Env) -> String {
    let (mut circle, mut extent, mut sizes) = (false, None, Vec::new());
    for &t in tokens {
        if is_shape(t) { circle = crate::ascii::eq_ci(t, "circle"); }
        else if is_extent(t) { extent = Some(t); }
        else if let Some(lp) = parse_length_or_pct(t, env.0, env.2) { sizes.push(lp); }
    }
    if (1..=2).contains(&sizes.len()) {
        let mut out = String::with_capacity(sizes.len() * 8);
        for (index, lp) in sizes.iter().enumerate() {
            if index > 0 { out.push(' '); }
            push_resolved_lp(&mut out, *lp, true);
        }
        return out;
    }
    let ext = extent.and_then(|e| if crate::ascii::eq_ci(e, "farthest-corner") { None } else { Some(e.to_ascii_lowercase()) });
    match (circle, ext) {
        (true, Some(e)) => wrapped("circle ", &e, ""), (true, None) => "circle".to_owned(),
        (false, Some(e)) => e, (false, None) => String::new(),
    }
}
#[rustfmt::skip]
const POS_KEYWORDS: [(&str, &str); 5] = [("left", "0%"), ("top", "0%"), ("center", "50%"), ("right", "100%"), ("bottom", "100%")];
#[rustfmt::skip]
fn pos_kw_or_lp(tok: &str, env: &Env) -> String {
    if let Some((_, value)) = POS_KEYWORDS.iter().find(|(name, _)| crate::ascii::eq_ci(tok, name)) { return (*value).to_owned(); }
    if let Some(lp) = parse_length_or_pct(tok, env.0, env.2) { return fmt_resolved_lp(lp, false); }
    tok.to_ascii_lowercase()
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn format_at_position(tokens: &[&str], env: &Env) -> String {
    let (x, y) = match tokens.len() {
        1 => {
            let Some(t) = tokens.first().copied() else { return String::new(); };
            if is_vert(t) { ("50%".to_owned(), pos_kw_or_lp(t, env)) } else { (pos_kw_or_lp(t, env), "50%".to_owned()) }
        }
        2 => {
            let (Some(a), Some(b)) = (tokens.first().copied(), tokens.get(1).copied()) else { return String::new(); };
            if is_vert(a) || is_horiz(b) { (pos_kw_or_lp(b, env), pos_kw_or_lp(a, env)) }
            else { (pos_kw_or_lp(a, env), pos_kw_or_lp(b, env)) }
        }
        _ => {
            let mut out = String::with_capacity(tokens.len() * 6 + 3);
            out.push_str("at ");
            for (index, t) in tokens.iter().enumerate() {
                if index > 0 { out.push(' '); }
                out.push_str(&pos_kw_or_lp(t, env));
            }
            return out;
        }
    };
    if x == "50%" && y == "50%" { String::new() }
    else {
        let mut out = String::with_capacity(x.len() + y.len() + 4);
        out.push_str("at "); out.push_str(&x); out.push(' '); out.push_str(&y); out
    }
}
#[rustfmt::skip] const SHAPE_EXTENTS: [&str; 4] = ["closest-side", "farthest-side", "closest-corner", "farthest-corner"];
#[rustfmt::skip] fn is_extent(token: &str) -> bool { SHAPE_EXTENTS.iter().any(|extent| crate::ascii::eq_ci(token, extent)) }
#[rustfmt::skip]
fn nonneg_lp(token: &str, env: &Env) -> Option<LengthPct> {
    let value = length(token, env)?;
    let negative = matches!(value, LengthPct::Px(v) | LengthPct::Pct(v) if v < 0.0);
    (!negative || token.contains('(')).then_some(value)
}
#[rustfmt::skip] fn tok_at<'a>(tokens: &[&'a str], i: usize) -> &'a str { tokens.get(i).copied().unwrap_or("") }
#[rustfmt::skip] fn is_shape(token: &str) -> bool { crate::ascii::eq_ci(token, "circle") || crate::ascii::eq_ci(token, "ellipse") }
#[rustfmt::skip] #[cold] #[inline(never)]
fn ending_shape_end(tokens: &[&str], start: usize, env: &Env) -> Option<usize> {
    let tok = *tokens.get(start)?;
    let mut i = start;
    if is_extent(tok) { i += 1; return Some(i + usize::from(is_shape(tok_at(tokens, i)))); }
    if is_shape(tok) {
        i += 1;
        let next = tok_at(tokens, i);
        if is_extent(next) { return Some(i + 1); }
        if crate::ascii::eq_ci(tok, "circle") { return Some(i + usize::from(parse_px_nonneg(next, env.0, env.2).is_some())); }
        if i + 1 < tokens.len() && nonneg_lp(next, env).is_some() && nonneg_lp(tok_at(tokens, i + 1), env).is_some() { return Some(i + 2); }
        return Some(i);
    }
    if parse_px_nonneg(tok, env.0, env.2).is_some() {
        i += 1;
        let next = tok_at(tokens, i);
        if nonneg_lp(next, env).is_some() { i += 1; return Some(i + usize::from(crate::ascii::eq_ci(tok_at(tokens, i), "ellipse"))); }
        if crate::ascii::eq_ci(next, "ellipse") && tokens.get(i + 1).is_some_and(|t| nonneg_lp(t, env).is_some()) { return Some(i + 2); }
        return Some(i + usize::from(crate::ascii::eq_ci(next, "circle")));
    }
    if !matches!(nonneg_lp(tok, env), Some(LengthPct::Pct(_))) { return None; }
    i += 1;
    let y = *tokens.get(i)?;
    if nonneg_lp(y, env).is_some() { i += 1; return Some(i + usize::from(crate::ascii::eq_ci(tok_at(tokens, i), "ellipse"))); }
    if crate::ascii::eq_ci(y, "ellipse") { nonneg_lp(tokens.get(i + 1)?, env)?; return Some(i + 2); }
    None
}
#[rustfmt::skip] #[derive(Clone, Copy, PartialEq)] enum PosKind { Center, Len, HSide, VSide, Other }
#[rustfmt::skip] #[inline(never)]
fn pos_kind(token: &str, env: &Env) -> PosKind {
    if crate::ascii::eq_ci(token, "center") { return PosKind::Center; }
    if length(token, env).is_some() { return PosKind::Len; }
    if is_horiz(token) { return PosKind::HSide; }
    if is_vert(token) { return PosKind::VSide; }
    PosKind::Other
}
#[rustfmt::skip] fn tok_is(tokens: &[&str], i: usize, kw: &str) -> bool { tokens.get(i).is_some_and(|t| crate::ascii::eq_ci(t, kw)) }
#[rustfmt::skip] fn tok_kind(tokens: &[&str], i: usize, env: &Env) -> PosKind { tokens.get(i).map_or(PosKind::Other, |t| pos_kind(t, env)) }
#[rustfmt::skip] #[inline(never)]
fn pos_component(tokens: &[&str], i: &mut usize, side: PosKind, env: &Env) -> Option<u8> {
    let kind = pos_kind(tokens.get(*i)?, env);
    if kind == PosKind::Center || kind == PosKind::Len { *i += 1; return Some(1); }
    if kind != side { return None; }
    *i += 1;
    if tok_kind(tokens, *i, env) == PosKind::Len { *i += 1; return Some(2); }
    Some(1)
}
#[rustfmt::skip] #[cold] #[inline(never)]
fn position_counts(tokens: &[&str], i: &mut usize, env: &Env) -> Option<(u8, u8)> {
    let start = *i;
    let kind = pos_kind(tokens.get(start)?, env);
    if let Some(xc) = pos_component(tokens, i, PosKind::HSide, env) {
        if kind == PosKind::Center {
            if let Some(yc) = pos_component(tokens, i, PosKind::VSide, env) { return Some((xc, yc)); }
            if let Some(x2) = pos_component(tokens, i, PosKind::HSide, env) { return Some((x2, 1)); }
            return Some((xc, 1));
        }
        if kind == PosKind::HSide {
            if tok_is(tokens, *i, "center") { *i += 1; return Some((xc, 1)); }
            if let Some(yc) = pos_component(tokens, i, PosKind::VSide, env) { return Some((xc, yc)); }
            return Some((1, 1));
        }
        if let Some(yc) = pos_component(tokens, i, PosKind::VSide, env) { return Some((xc, yc)); }
        if tok_is(tokens, *i, "center") || tok_kind(tokens, *i, env) == PosKind::Len { *i += 1; }
        return Some((xc, 1));
    }
    if kind != PosKind::VSide { return None; }
    *i = start + 1;
    let yc = if tok_kind(tokens, *i, env) == PosKind::Len { *i += 1; 2 } else { 1 };
    if tok_is(tokens, *i, "center") { *i += 1; return Some((1, yc)); }
    if let Some(xc) = pos_component(tokens, i, PosKind::HSide, env) { return Some((xc, yc)); }
    *i = start + 1;
    Some((1, 1))
}
#[rustfmt::skip]
fn at_position_end(tokens: &[&str], start: usize, env: &Env) -> Option<usize> {
    if !crate::ascii::eq_ci(tokens.get(start)?, "at") { return None; }
    let mut i = start + 1;
    let counts = position_counts(tokens, &mut i, env)?;
    (counts.0 == counts.1).then_some(i)
}
#[rustfmt::skip]
fn unary_filter(op: &FilterOp) -> Option<(&'static FilterSpec, f32)> {
    let (index, value) = match op {
        FilterOp::Blur(v) => (0, *v), FilterOp::Brightness(v) => (1, *v), FilterOp::Contrast(v) => (2, *v),
        FilterOp::Saturate(v) => (3, *v), FilterOp::Grayscale(v) => (4, *v), FilterOp::Invert(v) => (5, *v),
        FilterOp::Opacity(v) => (6, *v), FilterOp::Sepia(v) => (7, *v), FilterOp::HueRotate(v) => (8, *v),
        FilterOp::DropShadow { .. } | FilterOp::Url(_) => return None,
    };
    Some((FILTER_SPECS.get(index)?, value))
}
#[rustfmt::skip]
pub fn write_filter_list(filters: &[FilterOp], current: Rgba8) -> String {
    if filters.is_empty() { return "none".to_owned(); }
    let mut out = String::new();
    for (index, op) in filters.iter().enumerate() {
        if index > 0 { out.push(' '); }
        match op {
            FilterOp::DropShadow { offset_x, offset_y, blur, color } => {
                out.push_str("drop-shadow(");
                push_color(color.unwrap_or(current), &mut out);
                for value in [*offset_x, *offset_y, *blur] { out.push(' '); push_num(&mut out, value); out.push_str("px"); }
                out.push(')');
            }
            FilterOp::Url(url) => push_url(&mut out, url),
            _ => { if let Some((spec, value)) = unary_filter(op) { push_fn(&mut out, spec.name, value, spec.suffix); } }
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
        let mut input = String::from("linear-gradient(");
        input.push_str(&stops);
        input.push(')');
        assert_eq!(images(&input), None);
    }
}
