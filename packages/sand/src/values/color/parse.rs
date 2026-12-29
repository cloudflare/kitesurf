// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Color parsing over the crate tokenizer: rgb(), hsl(), hwb() and calc components.
use super::convert::{normalize, normalize_hue};
use super::super::named_colors::{cmp_lower, lookup};
use super::{Color, ColorSpace, SpecifiedColor, IS_LEGACY_SRGB, MAX_COLOR_DEPTH};
use crate::ascii::eq_ci;
use crate::limits::StyleLimits;
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::{unescape_css, Span, Token, TokenKind};
use crate::values::calc::{
    eval_angle_at_depth, eval_number_at_depth, parse_length_or_pct_at_depth, EvalContext,
    ResolvedLengthPct,
};
use std::borrow::Cow;
/// Lowercase and sorted, for the binary search in `system_color`.
static SYSTEM_COLORS: [&str; 42] = [
    "accentcolor",
    "accentcolortext",
    "activeborder",
    "activecaption",
    "activetext",
    "appworkspace",
    "background",
    "buttonborder",
    "buttonface",
    "buttonhighlight",
    "buttonshadow",
    "buttontext",
    "canvas",
    "canvastext",
    "captiontext",
    "field",
    "fieldtext",
    "graytext",
    "highlight",
    "highlighttext",
    "inactiveborder",
    "inactivecaption",
    "inactivecaptiontext",
    "infobackground",
    "infotext",
    "linktext",
    "mark",
    "marktext",
    "menu",
    "menutext",
    "scrollbar",
    "selecteditem",
    "selecteditemtext",
    "threeddarkshadow",
    "threedface",
    "threedhighlight",
    "threedlightshadow",
    "threedshadow",
    "visitedtext",
    "window",
    "windowframe",
    "windowtext",
];
fn system_color(name: &str) -> Option<&'static str> {
    let index = SYSTEM_COLORS
        .binary_search_by(|entry| cmp_lower(entry, name))
        .ok()?;
    SYSTEM_COLORS.get(index).copied()
}
const ANGLE_UNITS: [(&str, f32); 4] = [
    ("deg", 1.0),
    ("grad", 0.9),
    ("rad", 180.0 / std::f32::consts::PI),
    ("turn", 360.0),
];
struct Ctx<'a> {
    eval: &'a EvalContext,
    limits: &'a StyleLimits,
}
struct Stream<'a> {
    src: &'a str,
    tokens: &'a [Token],
    pos: usize,
}
impl<'a> Stream<'a> {
    fn new(src: &'a str, tokens: &'a [Token]) -> Self {
        Self {
            src,
            tokens,
            pos: 0,
        }
    }
    fn peek(&mut self) -> Option<Token> {
        while self
            .tokens
            .get(self.pos)
            .is_some_and(|t| t.kind == TokenKind::Whitespace)
        {
            self.pos += 1;
        }
        self.tokens.get(self.pos).copied()
    }
    fn bump(&mut self) -> Option<Token> {
        let token = self.peek()?;
        self.pos += 1;
        Some(token)
    }
    fn at_end(&mut self) -> bool {
        self.peek().is_none_or(|t| t.kind == TokenKind::Eof)
    }
    fn text(&self, token: Token) -> &'a str {
        token.span.slice(self.src)
    }
    fn ident(&mut self) -> Option<Cow<'a, str>> {
        let token = self.bump()?;
        if token.kind != TokenKind::Ident {
            return None;
        }
        Some(unescape_css(self.text(token)))
    }
    fn close_index(&self, open: usize) -> Option<usize> {
        let mut depth = 0i32;
        for (index, token) in self.tokens.iter().enumerate().skip(open) {
            let open_tok = matches!(token.kind, TokenKind::Function | TokenKind::LParen);
            depth += i32::from(open_tok) - i32::from(token.kind == TokenKind::RParen);
            if depth == 0 {
                return Some(index);
            }
        }
        None
    }
    fn eat(&mut self, pred: impl FnOnce(TokenKind) -> bool) -> bool {
        let found = self.peek().is_some_and(|t| pred(t.kind));
        self.pos += usize::from(found);
        found
    }
    fn take_function(&mut self) -> Option<(&'a str, &'a [Token])> {
        let func = self.bump()?;
        let close = self.close_index(self.pos - 1)?;
        let end = *self.tokens.get(close)?;
        let text = self
            .src
            .get(func.span.start as usize..end.span.end as usize)?;
        let body = self.tokens.get(self.pos..close)?;
        self.pos = close + 1;
        Some((text, body))
    }
}
struct CalcChannels<'a> {
    eval: &'a EvalContext,
    limits: &'a StyleLimits,
    depth: u8,
}

/// Deepest color function nesting allowed by `limits` and the color cap.
fn max_color_depth(limits: &StyleLimits) -> u8 {
    let nesting = u8::try_from(limits.max_nesting_depth).unwrap_or(u8::MAX);
    MAX_COLOR_DEPTH.min(nesting)
}

pub fn parse_specified_color(
    input: &str,
    eval: &EvalContext,
    limits: &StyleLimits,
) -> Option<SpecifiedColor> {
    parse_specified_color_at_depth(input, eval, limits, 0)
}

pub(crate) fn parse_specified_color_at_depth(
    input: &str,
    eval: &EvalContext,
    limits: &StyleLimits,
    depth: u8,
) -> Option<SpecifiedColor> {
    if depth > max_color_depth(limits) {
        return None;
    }
    match fast_color(css_trimmed(input)) {
        FastColor::Parsed(color) => Some(color),
        FastColor::Rejected => None,
        FastColor::Fallback => parse_with_tokenizer(input, eval, limits, depth),
    }
}
enum FastColor {
    Parsed(SpecifiedColor),
    Rejected,
    Fallback,
}
const MAX_KEYWORD_LEN: usize = 24;
// Plain ASCII hex colors and color keywords skip the CSS tokenizer.
fn fast_color(trimmed: &str) -> FastColor {
    let bytes = trimmed.as_bytes();
    let Some(&first) = bytes.first() else {
        return FastColor::Rejected;
    };
    if first == b'#' {
        return fast_hex(trimmed);
    }
    let alphabetic = bytes.len() <= MAX_KEYWORD_LEN && bytes.iter().all(u8::is_ascii_alphabetic);
    if !alphabetic {
        return FastColor::Fallback;
    }
    parse_keyword(trimmed).map_or(FastColor::Rejected, FastColor::Parsed)
}
// A leading `#` that is not plain hex digits falls back to the tokenizer.
fn fast_hex(trimmed: &str) -> FastColor {
    let digits = &trimmed[1..];
    let bytes = digits.as_bytes();
    let clean = matches!(bytes.len(), 3 | 4 | 6 | 8) && bytes.iter().all(u8::is_ascii_hexdigit);
    if !clean {
        return FastColor::Fallback;
    }
    parse_hex(digits).map_or(FastColor::Fallback, |color| {
        FastColor::Parsed(SpecifiedColor::Absolute(color.adjust_computed()))
    })
}
fn css_trimmed(input: &str) -> &str {
    input.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{0C}'))
}

fn parse_with_tokenizer(
    input: &str,
    eval: &EvalContext,
    limits: &StyleLimits,
    depth: u8,
) -> Option<SpecifiedColor> {
    with_tokens(input, limits, |tokens| {
        let ctx = Ctx { eval, limits };
        let mut stream = Stream::new(input, tokens);
        let color = parse_color(&mut stream, &ctx, depth)?;
        stream.at_end().then_some(color)
    })
}
fn parse_color(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    if depth > max_color_depth(ctx.limits) {
        return None;
    }
    let token = stream.peek()?;
    match token.kind {
        TokenKind::Hash { .. } => {
            stream.bump();
            let name = unescape_css(stream.text(token).strip_prefix('#')?);
            Some(SpecifiedColor::Absolute(
                parse_hex(&name)?.adjust_computed(),
            ))
        }
        TokenKind::Ident => {
            let name = stream.ident()?;
            parse_keyword(&name)
        }
        TokenKind::Function => parse_function(stream, ctx, depth),
        _ => None,
    }
}
fn parse_function(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let raw = stream.peek()?;
    let name = unescape_css(stream.text(raw).strip_suffix('(')?);
    let (_, body_tokens) = stream.take_function()?;
    let mut body = Stream::new(stream.src, body_tokens);
    let color = if eq_ci(&name, "rgb") || eq_ci(&name, "rgba") {
        parse_rgb_or_hsl(&mut body, ctx, depth, FnKind::Rgb)
    } else if eq_ci(&name, "hsl") || eq_ci(&name, "hsla") {
        parse_rgb_or_hsl(&mut body, ctx, depth, FnKind::Hsl)
    } else if eq_ci(&name, "hwb") {
        parse_channels(&mut body, ctx, FnKind::Hwb, depth)
    } else {
        None
    }?;
    body.at_end().then_some(color)
}
fn parse_hex(hex: &str) -> Option<Color> {
    let bytes = hex.as_bytes();
    if !matches!(bytes.len(), 3 | 4 | 6 | 8) {
        return None;
    }
    let mut out = [0u8, 0, 0, 255];
    let expand = bytes.len() <= 4;
    for (slot, chunk) in out.iter_mut().zip(bytes.chunks(if expand { 1 } else { 2 })) {
        let hi = *chunk.first()?;
        *slot = if expand {
            hex_nibble(hi)? * 17
        } else {
            (hex_nibble(hi)? << 4) | hex_nibble(*chunk.get(1)?)?
        };
    }
    Some(Color::srgb_legacy(
        out[0],
        out[1],
        out[2],
        f32::from(out[3]) / 255.0,
    ))
}
fn hex_nibble(b: u8) -> Option<u8> {
    Some(match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => return None,
    })
}
fn parse_keyword(name: &str) -> Option<SpecifiedColor> {
    if eq_ci(name, "transparent") {
        return Some(SpecifiedColor::Absolute(
            Color::TRANSPARENT_BLACK.adjust_computed(),
        ));
    }
    if eq_ci(name, "currentcolor") {
        return Some(SpecifiedColor::CurrentColor);
    }
    if let Some([r, g, b]) = lookup(name) {
        let color = Color::srgb_legacy(r, g, b, 1.0);
        return Some(SpecifiedColor::Absolute(color.adjust_computed()));
    }
    system_color(name).map(SpecifiedColor::System)
}
fn angle_degrees(value: f32, unit: &str) -> Option<f32> {
    ANGLE_UNITS
        .iter()
        .find_map(|&(name, factor)| eq_ci(unit, name).then_some(value * factor))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArgKind {
    NumberPct,
    NumberAngle,
    PercentageOnly,
    NumberOnly,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FnKind {
    Rgb,
    Hsl,
    Hwb,
}
/// Per-function metadata: bases and output space.
struct FnSpec {
    space: ColorSpace,
    bases: [f32; 3],
}
impl FnSpec {
    const fn new(space: ColorSpace, bases: [f32; 3]) -> Self {
        Self { space, bases }
    }
}
const FN_SPECS: [FnSpec; 3] = [
    FnSpec::new(ColorSpace::Srgb, [255.0; 3]),
    FnSpec::new(ColorSpace::Hsl, [1.0, 100.0, 100.0]),
    FnSpec::new(ColorSpace::Hwb, [1.0, 100.0, 100.0]),
];
impl FnKind {
    fn index(self) -> usize {
        match self {
            Self::Rgb => 0,
            Self::Hsl => 1,
            Self::Hwb => 2,
        }
    }
    fn spec(self) -> &'static FnSpec {
        &FN_SPECS[self.index()]
    }
    fn space(self) -> ColorSpace {
        self.spec().space
    }
    fn comp_kind(self, index: usize) -> ArgKind {
        if self.space().hue_index() == Some(index) {
            ArgKind::NumberAngle
        } else {
            ArgKind::NumberPct
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Val {
    Number(f32),
    Percentage(f32),
    Angle(f32),
}
impl Val {
    pub(crate) fn to_number(self, basis: f32) -> f32 {
        match self {
            Self::Number(v) | Self::Angle(v) => v,
            Self::Percentage(p) => p * basis,
        }
    }
    pub(crate) fn degrees(self) -> Option<f32> {
        match self {
            Self::Number(v) | Self::Angle(v) => Some(v),
            Self::Percentage(_) => None,
        }
    }
}
#[derive(Clone, Debug)]
pub(crate) enum Comp {
    None,
    Number(f32),
    Percentage(f32),
    Angle(f32),
    AlphaOmitted,
}
fn kind_accepts(kind: ArgKind, val: Val) -> bool {
    match kind {
        ArgKind::NumberPct => matches!(val, Val::Number(_) | Val::Percentage(_)),
        ArgKind::NumberAngle => matches!(val, Val::Number(_) | Val::Angle(_)),
        ArgKind::PercentageOnly => matches!(val, Val::Percentage(_)),
        ArgKind::NumberOnly => matches!(val, Val::Number(_)),
    }
}
fn checked_val(kind: ArgKind, val: Val) -> Option<Comp> {
    if !kind_accepts(kind, val) {
        return None;
    }
    Some(match val {
        Val::Number(v) => Comp::Number(v),
        Val::Percentage(p) => Comp::Percentage(p),
        Val::Angle(d) => Comp::Angle(d),
    })
}
fn literal_comp(stream: &mut Stream, kind: ArgKind, value: f32, val: Val) -> Option<Comp> {
    stream.bump();
    value
        .is_finite()
        .then_some(val)
        .and_then(|v| checked_val(kind, v))
}
fn parse_calc_component(stream: &mut Stream, kind: ArgKind, cc: &CalcChannels) -> Option<Comp> {
    let (text, _) = stream.take_function()?;
    let val = eval_calc_expr(text, kind, cc)?;
    checked_val(kind, val)
}
fn parse_component(s: &mut Stream, kind: ArgKind, none: bool, cc: &CalcChannels) -> Option<Comp> {
    let token = s.peek()?;
    match token.kind {
        TokenKind::Ident => {
            let ident = s.ident()?;
            if eq_ci(&ident, "none") {
                return none.then_some(Comp::None);
            }
            None
        }
        TokenKind::Number { value, .. } => literal_comp(s, kind, value, Val::Number(value)),
        TokenKind::Percentage(value) => {
            literal_comp(s, kind, value, Val::Percentage(value / 100.0))
        }
        TokenKind::Dimension {
            value,
            unit_start,
            unit_end,
        } => {
            s.bump();
            if !value.is_finite() {
                return None;
            }
            let unit = unescape_css(Span::new(unit_start, unit_end).slice(s.src));
            checked_val(kind, Val::Angle(angle_degrees(value, &unit)?))
        }
        TokenKind::Function => parse_calc_component(s, kind, cc),
        _ => None,
    }
}
fn parse_modern_alpha(stream: &mut Stream, cc: &CalcChannels) -> Option<Comp> {
    if stream.eat(|k| matches!(k, TokenKind::Delim('/'))) {
        parse_component(stream, ArgKind::NumberPct, true, cc)
    } else {
        Some(Comp::AlphaOmitted)
    }
}
fn parse_rest(
    stream: &mut Stream,
    kind: FnKind,
    cc: &CalcChannels,
    first: Comp,
) -> Option<SpecifiedColor> {
    let c1 = parse_component(stream, kind.comp_kind(1), true, cc)?;
    let c2 = parse_component(stream, kind.comp_kind(2), true, cc)?;
    let alpha = parse_modern_alpha(stream, cc)?;
    finish_function(kind, [first, c1, c2], alpha)
}
fn parse_legacy(
    stream: &mut Stream,
    ctx: &Ctx,
    kind: FnKind,
    first: Comp,
    arg_kind: ArgKind,
    depth: u8,
) -> Option<SpecifiedColor> {
    let cc = CalcChannels {
        eval: ctx.eval,
        limits: ctx.limits,
        depth,
    };
    let second = parse_component(stream, arg_kind, false, &cc)?;
    if !stream.eat(|k| k == TokenKind::Comma) {
        return None;
    }
    let third = parse_component(stream, arg_kind, false, &cc)?;
    let alpha = if stream.eat(|k| k == TokenKind::Comma) {
        parse_component(stream, ArgKind::NumberPct, false, &cc)?
    } else {
        Comp::AlphaOmitted
    };
    finish_function(kind, [first, second, third], alpha)
}
fn parse_rgb_or_hsl(
    stream: &mut Stream,
    ctx: &Ctx,
    depth: u8,
    kind: FnKind,
) -> Option<SpecifiedColor> {
    let cc = CalcChannels {
        eval: ctx.eval,
        limits: ctx.limits,
        depth,
    };
    let first = parse_component(stream, kind.comp_kind(0), true, &cc)?;
    if !matches!(first, Comp::None) && stream.eat(|k| k == TokenKind::Comma) {
        let arg_kind = if kind == FnKind::Hsl {
            ArgKind::PercentageOnly
        } else {
            match &first {
                Comp::Percentage(_) => ArgKind::PercentageOnly,
                Comp::Number(_) => ArgKind::NumberOnly,
                _ => return None,
            }
        };
        return parse_legacy(stream, ctx, kind, first, arg_kind, depth);
    }
    parse_rest(stream, kind, &cc, first)
}
#[inline(never)]
fn parse_channels(
    stream: &mut Stream,
    ctx: &Ctx,
    kind: FnKind,
    depth: u8,
) -> Option<SpecifiedColor> {
    let cc = CalcChannels {
        eval: ctx.eval,
        limits: ctx.limits,
        depth,
    };
    let first = parse_component(stream, kind.comp_kind(0), true, &cc)?;
    parse_rest(stream, kind, &cc, first)
}
fn finish_function(kind: FnKind, comps: [Comp; 3], alpha: Comp) -> Option<SpecifiedColor> {
    let result = compute_function(kind, &comps, &alpha);
    Some(SpecifiedColor::Absolute(result.adjust_computed()))
}
fn pct_val(p: f32) -> Val {
    Val::Percentage((f64::from(p) / 100.0) as f32)
}
fn eval_calc_expr(text: &str, kind: ArgKind, channels: &CalcChannels) -> Option<Val> {
    let trimmed = text.trim();
    if eq_ci(trimmed, "calc(infinity)") {
        return Some(Val::Number(f32::INFINITY));
    }
    if eq_ci(trimmed, "calc(-infinity)") {
        return Some(Val::Number(f32::NEG_INFINITY));
    }
    let depth = usize::from(channels.depth);
    match kind {
        ArgKind::NumberAngle => eval_angle_at_depth(trimmed, channels.eval, channels.limits, depth)
            .map(|d| Val::Angle(d as f32))
            .or_else(|| {
                eval_number_at_depth(trimmed, channels.eval, channels.limits, depth)
                    .map(|v| Val::Number(v as f32))
            }),
        ArgKind::PercentageOnly => {
            match parse_length_or_pct_at_depth(trimmed, channels.eval, channels.limits, depth)? {
                ResolvedLengthPct::Pct(p) => Some(pct_val(p)),
                ResolvedLengthPct::Calc { px: 0.0, pct } => Some(pct_val(pct)),
                _ => None,
            }
        }
        ArgKind::NumberOnly => eval_number_at_depth(trimmed, channels.eval, channels.limits, depth)
            .map(|v| Val::Number(v as f32)),
        ArgKind::NumberPct => {
            match parse_length_or_pct_at_depth(trimmed, channels.eval, channels.limits, depth) {
                Some(ResolvedLengthPct::Pct(p)) => Some(pct_val(p)),
                Some(ResolvedLengthPct::Calc { px: 0.0, pct }) => Some(pct_val(pct)),
                _ => eval_number_at_depth(trimmed, channels.eval, channels.limits, depth)
                    .map(|v| Val::Number(v as f32)),
            }
        }
    }
}
fn eval_comp(comp: &Comp) -> Option<Val> {
    match comp {
        Comp::None => None,
        Comp::Number(v) => Some(Val::Number(*v)),
        Comp::Percentage(p) => Some(Val::Percentage(*p)),
        Comp::Angle(d) => Some(Val::Angle(*d)),
        Comp::AlphaOmitted => Some(Val::Number(1.0)),
    }
}
fn hue(h: f32) -> f32 {
    if h.is_finite() {
        normalize_hue(h)
    } else {
        h
    }
}
fn clamp_floor(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}
fn map_val(v: Option<Val>, basis: f32) -> Option<f32> {
    v.map(|v| v.to_number(basis))
}
fn compute_function(kind: FnKind, comps: &[Comp; 3], alpha: &Comp) -> Color {
    let mut vals = [None; 3];
    for i in 0..3 {
        vals[i] = eval_comp(&comps[i]);
    }
    let alpha = eval_comp(alpha).map(|v| normalize(v.to_number(1.0)).clamp(0.0, 1.0));
    let spec = kind.spec();
    match kind {
        FnKind::Rgb => rgb_function(vals, alpha),
        FnKind::Hsl | FnKind::Hwb => hsl_hwb_function(kind, spec, vals, alpha),
    }
}
/// Legacy `rgb()`: 0-255 channels, rounded to 8 bits.
fn rgb_function(vals: [Option<Val>; 3], alpha: Option<f32>) -> Color {
    let scale = |v: Val| f32::from(clamp_floor(v.to_number(255.0))) / 255.0;
    let comps = vals.map(|v| v.map(scale));
    let mut color = Color::from_options(ColorSpace::Srgb, comps, alpha);
    color.flags |= IS_LEGACY_SRGB;
    color
}
/// Legacy `hsl()`/`hwb()`: percentage channels, `hsl()` clamps s and l to 0..100.
fn hsl_hwb_function(
    kind: FnKind,
    spec: &FnSpec,
    vals: [Option<Val>; 3],
    alpha: Option<f32>,
) -> Color {
    let clamp = kind == FnKind::Hsl;
    let pct = |v: Option<Val>, basis: f32| {
        map_val(v, basis).map(|n| if clamp { n.clamp(0.0, 100.0) } else { n })
    };
    // ArgKind::NumberAngle rejects percentages, so degrees() matches to_number(1.0).
    let h = vals[0].map(|v| hue(v.degrees().unwrap_or(0.0)));
    let (s, l) = (pct(vals[1], spec.bases[1]), pct(vals[2], spec.bases[2]));
    let legacy = h.is_some() && s.is_some() && l.is_some() && alpha.is_some();
    let space = if kind == FnKind::Hsl {
        ColorSpace::Hsl
    } else {
        ColorSpace::Hwb
    };
    let mut color = Color::from_options(space, [h, s, l], alpha);
    color.flags |= if legacy { IS_LEGACY_SRGB } else { 0 };
    color
}
#[cfg(test)]
mod fast_path_tests {
    use super::*;

    fn spec(input: &str) -> Option<SpecifiedColor> {
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        parse_specified_color(input, &eval, &limits)
    }

    fn assert_parity(input: &str) {
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let fast = parse_specified_color(input, &eval, &limits);
        let slow = parse_with_tokenizer(input, &eval, &limits, 0);
        assert_eq!(format!("{fast:?}"), format!("{slow:?}"), "input: {input:?}");
    }

    fn resolved(input: &str) -> Color {
        spec(input)
            .expect("color")
            .resolve(Color::BLACK, &|_| Color::BLACK)
    }

    fn mixed_case(name: &str) -> String {
        let mut chars = name.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
            None => String::new(),
        }
    }

    #[test]
    fn ascii_fast_path_matches_tokenizer() {
        for input in [
            "#f0a",
            "#f0a8",
            "#112233",
            "#11223344",
            "red",
            "RebeccaPurple",
            "transparent",
            "currentColor",
            "Canvas",
            "CanvasText",
            "ButtonFace",
            "  red\t",
            "\n#112233 ",
            "",
            "   ",
            "notacolor",
            "/*c*/red",
            "#ff",
            "#ggg",
            "rgb(1 2 3)",
            "red blue",
            "\\72 ed",
            "#FFF",
            "RED",
        ] {
            assert_parity(input);
        }
    }

    #[test]
    fn ascii_fast_path_results() {
        for input in [
            "#f0a",
            "#f0a8",
            "#112233",
            "#11223344",
            "red",
            "RebeccaPurple",
            "transparent",
            "  #112233\n",
            "/*c*/red",
        ] {
            assert!(matches!(spec(input), Some(SpecifiedColor::Absolute(_))));
        }
        assert!(matches!(
            spec("currentColor"),
            Some(SpecifiedColor::CurrentColor)
        ));
        assert!(matches!(
            spec("Canvas"),
            Some(SpecifiedColor::System("canvas"))
        ));
        assert!(spec("notacolor").is_none());
        assert!(spec("   ").is_none());
    }

    #[test]
    fn system_colors_lower_sorted_and_complete() {
        const SYSTEMS: &str = "accentcolor accentcolortext activeborder activecaption activetext appworkspace background buttonborder buttonface buttonhighlight buttonshadow buttontext canvas canvastext captiontext field fieldtext graytext highlight highlighttext inactiveborder inactivecaption inactivecaptiontext infobackground infotext linktext mark marktext menu menutext scrollbar selecteditem selecteditemtext threeddarkshadow threedface threedhighlight threedlightshadow threedshadow visitedtext window windowframe windowtext";
        assert!(SYSTEM_COLORS.windows(2).all(|w| w[0] < w[1]));
        let mut expected: Vec<&str> = SYSTEMS.split_ascii_whitespace().collect();
        expected.sort_unstable();
        assert_eq!(&expected[..], &SYSTEM_COLORS[..]);
    }

    #[test]
    fn every_named_color_resolves_like_table_value() {
        for entry in crate::values::named_colors::NAMED_COLOR_TABLE.iter() {
            let name = entry.name();
            let [r, g, b] = entry.rgb();
            let hex = format!("#{r:02x}{g:02x}{b:02x}");
            let expected = resolved(&hex);
            for variant in [name.to_owned(), name.to_ascii_uppercase(), mixed_case(name)] {
                assert_eq!(resolved(&variant), expected, "input {variant}");
            }
        }
    }

    #[test]
    fn every_system_color_resolves_case_insensitively() {
        for entry in SYSTEM_COLORS {
            for variant in [
                entry.to_owned(),
                entry.to_ascii_uppercase(),
                mixed_case(entry),
            ] {
                assert!(
                    matches!(spec(&variant), Some(SpecifiedColor::System(name)) if name == entry),
                    "input {variant}"
                );
            }
        }
    }
}
