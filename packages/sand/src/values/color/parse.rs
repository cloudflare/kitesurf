// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Color parsing over the crate tokenizer: CSS Color 4/5 syntax and calc components.
use super::expr::{
    channel_color, compute_function, omitted_weight, resolve_contrast, ArgKind, ColorExpr, Comp,
    ExprKind, FnKind, FunctionExpr, MixExpr, MixItemExpr, Val,
};
use super::mix::{mix_many, HueMethod, Interpolation, NORMALIZE_WEIGHTS, RESULT_MODERN};
use super::super::named_colors::{cmp_lower, lookup};
use super::serialize::push_f32_css;
use super::{Channel, Color, ColorSpace, SpecifiedColor, MAX_COLOR_DEPTH};
use crate::ascii::eq_ci;
use crate::limits::StyleLimits;
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::{unescape_css, Span, Token, TokenKind};
use crate::values::calc::{
    eval_angle_at_depth, eval_number_at_depth, is_math_function, parse_length_or_pct_at_depth,
    EvalContext, ResolvedLengthPct,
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
    dark_mode: bool,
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
    fn try_ident_ci(&mut self, word: &str) -> bool {
        let matched = self.peek().is_some_and(|t| {
            t.kind == TokenKind::Ident && eq_ci(&unescape_css(self.text(t)), word)
        });
        self.pos += usize::from(matched);
        matched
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
    get: &'a dyn Fn(Channel) -> Option<Option<f32>>,
    eval: &'a EvalContext,
    limits: &'a StyleLimits,
    depth: u8,
}
struct OriginCtx<'a> {
    allowed: u16,
    known: bool,
    channels: Option<Color>,
    kw_zero: bool,
    eval: &'a EvalContext,
    limits: &'a StyleLimits,
    depth: u8,
}
impl OriginCtx<'_> {
    fn calc_get(&self, ch: Channel) -> Option<Option<f32>> {
        if self.allowed & ch.bit() == 0 {
            return None;
        }
        if self.known {
            self.channels?.get_channel(ch).ok()
        } else {
            Some(Some(0.0))
        }
    }
}
fn allowed_mask(kind: FnKind) -> u16 {
    kind.space()
        .map_or(Channel::Alpha.bit(), ColorSpace::channel_mask)
}
fn origin_ctx<'a>(
    origin: &Option<SpecifiedColor>,
    kind: FnKind,
    ctx: &Ctx<'a>,
    depth: u8,
) -> OriginCtx<'a> {
    let absolute = origin.as_ref().and_then(SpecifiedColor::as_absolute);
    let known = origin.is_none() || absolute.is_some();
    OriginCtx {
        allowed: if origin.is_some() {
            allowed_mask(kind)
        } else {
            0
        },
        known,
        channels: absolute.map(|color| channel_color(kind, color)),
        kw_zero: kind.kw_none_zero(),
        eval: ctx.eval,
        limits: ctx.limits,
        depth,
    }
}

/// Deepest color function nesting allowed by `limits` and the color cap.
fn max_color_depth(limits: &StyleLimits) -> u8 {
    let nesting = u8::try_from(limits.max_nesting_depth).unwrap_or(u8::MAX);
    MAX_COLOR_DEPTH.min(nesting)
}

pub fn parse_specified_color(
    input: &str,
    dark_mode: bool,
    eval: &EvalContext,
    limits: &StyleLimits,
) -> Option<SpecifiedColor> {
    parse_specified_color_at_depth(input, dark_mode, eval, limits, 0)
}

pub(crate) fn parse_specified_color_at_depth(
    input: &str,
    dark_mode: bool,
    eval: &EvalContext,
    limits: &StyleLimits,
    depth: u8,
) -> Option<SpecifiedColor> {
    if depth > max_color_depth(limits) {
        return None;
    }
    match fast_color(css_trimmed(input), dark_mode) {
        FastColor::Parsed(color) => Some(color),
        FastColor::Rejected => None,
        FastColor::Fallback => parse_with_tokenizer(input, dark_mode, eval, limits, depth),
    }
}
enum FastColor {
    Parsed(SpecifiedColor),
    Rejected,
    Fallback,
}
const MAX_KEYWORD_LEN: usize = 24;
// Plain ASCII hex colors and color keywords skip the CSS tokenizer.
fn fast_color(trimmed: &str, dark_mode: bool) -> FastColor {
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
    parse_keyword(trimmed, dark_mode).map_or(FastColor::Rejected, FastColor::Parsed)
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
    dark_mode: bool,
    eval: &EvalContext,
    limits: &StyleLimits,
    depth: u8,
) -> Option<SpecifiedColor> {
    with_tokens(input, limits, |tokens| {
        let ctx = Ctx {
            dark_mode,
            eval,
            limits,
        };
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
            parse_keyword(&name, ctx.dark_mode)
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
    } else {
        parse_cold_function(&name, &mut body, ctx, depth)
    }?;
    body.at_end().then_some(color)
}
const SIMPLE_COLOR_FNS: [(&str, FnKind); 5] = [
    ("hwb", FnKind::Hwb),
    ("lab", FnKind::Lab),
    ("lch", FnKind::Lch),
    ("oklab", FnKind::Oklab),
    ("oklch", FnKind::Oklch),
];

#[cold]
#[inline(never)]
fn parse_cold_function(
    name: &str,
    body: &mut Stream,
    ctx: &Ctx,
    depth: u8,
) -> Option<SpecifiedColor> {
    if let Some((_, kind)) = SIMPLE_COLOR_FNS
        .iter()
        .find(|(option, _)| eq_ci(option, name))
    {
        let origin = parse_origin(body, ctx, depth)?;
        return parse_channels(body, ctx, origin, *kind, depth);
    }
    match name {
        _ if eq_ci(name, "color") => parse_color_fn(body, ctx, depth),
        _ if eq_ci(name, "alpha") => parse_alpha_fn(body, ctx, depth),
        _ if eq_ci(name, "color-mix") => parse_color_mix(body, ctx, depth),
        _ if eq_ci(name, "light-dark") => parse_light_dark(body, ctx, depth),
        _ if eq_ci(name, "contrast-color") => parse_contrast(body, ctx, depth),
        _ => None,
    }
}
fn parse_origin(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<Option<SpecifiedColor>> {
    if !stream.try_ident_ci("from") {
        return Some(None);
    }
    parse_origin_color(stream, ctx, depth).map(Some)
}
#[cold]
#[inline(never)]
fn parse_origin_color(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    parse_color(stream, ctx, depth + 1)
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
fn parse_keyword(name: &str, dark_mode: bool) -> Option<SpecifiedColor> {
    if eq_ci(name, "transparent") {
        return Some(SpecifiedColor::Absolute(
            Color::TRANSPARENT_BLACK.adjust_computed(),
        ));
    }
    if eq_ci(name, "currentcolor") {
        return Some(SpecifiedColor::CurrentColor);
    }
    if eq_ci(name, "-webkit-focus-ring-color") {
        let [r, g, b] = if dark_mode {
            [0xEE, 0xEE, 0xEE]
        } else {
            [0xE5, 0x97, 0x00]
        };
        return Some(SpecifiedColor::Absolute(
            Color::srgb_legacy(r, g, b, 1.0).adjust_computed(),
        ));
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
fn parse_calc_component(stream: &mut Stream, kind: ArgKind, oc: &OriginCtx) -> Option<Comp> {
    let (text, _) = stream.take_function()?;
    let get = |ch: Channel| oc.calc_get(ch);
    let channels = CalcChannels {
        get: &get,
        eval: oc.eval,
        limits: oc.limits,
        depth: oc.depth,
    };
    let val = eval_calc_expr(text, kind, &channels)?;
    if !kind_accepts(kind, val) {
        return None;
    }
    Some(if oc.known {
        checked_val(kind, val)?
    } else {
        Comp::Calc(text.to_owned())
    })
}
fn parse_component(s: &mut Stream, kind: ArgKind, none: bool, oc: &OriginCtx) -> Option<Comp> {
    let token = s.peek()?;
    match token.kind {
        TokenKind::Ident => {
            let ident = s.ident()?;
            if eq_ci(&ident, "none") {
                return none.then_some(Comp::None);
            }
            let ch = Channel::from_ident(&ident)?;
            if oc.allowed & ch.bit() == 0 {
                return None;
            }
            if !oc.known {
                return Some(Comp::Keyword(ch));
            }
            let value = oc.channels?.get_channel(ch).ok()?;
            Some(match value {
                Some(v) => Comp::Number(v),
                None if oc.kw_zero => Comp::Number(0.0),
                None => Comp::None,
            })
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
        TokenKind::Function => parse_calc_component(s, kind, oc),
        _ => None,
    }
}
fn parse_modern_alpha(stream: &mut Stream, oc: &OriginCtx) -> Option<Comp> {
    if stream.eat(|k| matches!(k, TokenKind::Delim('/'))) {
        parse_component(stream, ArgKind::NumberPct, true, oc)
    } else {
        Some(Comp::AlphaOmitted)
    }
}
fn parse_rest(
    stream: &mut Stream,
    ctx: &Ctx,
    origin: Option<SpecifiedColor>,
    kind: FnKind,
    oc: &OriginCtx,
    first: Comp,
) -> Option<SpecifiedColor> {
    let c1 = parse_component(stream, kind.comp_kind(1), true, oc)?;
    let c2 = parse_component(stream, kind.comp_kind(2), true, oc)?;
    let alpha = parse_modern_alpha(stream, oc)?;
    finish_function(kind, origin, [first, c1, c2], alpha, ctx)
}
fn parse_legacy(
    stream: &mut Stream,
    ctx: &Ctx,
    kind: FnKind,
    first: Comp,
    arg_kind: ArgKind,
    depth: u8,
) -> Option<SpecifiedColor> {
    let legacy = origin_ctx(&None, kind, ctx, depth);
    let second = parse_component(stream, arg_kind, false, &legacy)?;
    if !stream.eat(|k| k == TokenKind::Comma) {
        return None;
    }
    let third = parse_component(stream, arg_kind, false, &legacy)?;
    let alpha = if stream.eat(|k| k == TokenKind::Comma) {
        parse_component(stream, ArgKind::NumberPct, false, &legacy)?
    } else {
        Comp::AlphaOmitted
    };
    finish_function(kind, None, [first, second, third], alpha, ctx)
}
fn parse_rgb_or_hsl(
    stream: &mut Stream,
    ctx: &Ctx,
    depth: u8,
    kind: FnKind,
) -> Option<SpecifiedColor> {
    let origin = parse_origin(stream, ctx, depth)?;
    let oc = origin_ctx(&origin, kind, ctx, depth);
    let first = parse_component(stream, kind.comp_kind(0), true, &oc)?;
    if origin.is_none() && !matches!(first, Comp::None) && stream.eat(|k| k == TokenKind::Comma) {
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
    parse_rest(stream, ctx, origin, kind, &oc, first)
}
fn parse_color_fn(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let origin = parse_origin(stream, ctx, depth)?;
    let space = ColorSpace::parse_predefined(&stream.ident()?)?;
    parse_channels(stream, ctx, origin, FnKind::Color(space), depth)
}
#[inline(never)]
fn parse_channels(
    stream: &mut Stream,
    ctx: &Ctx,
    origin: Option<SpecifiedColor>,
    kind: FnKind,
    depth: u8,
) -> Option<SpecifiedColor> {
    let oc = origin_ctx(&origin, kind, ctx, depth);
    let first = parse_component(stream, kind.comp_kind(0), true, &oc)?;
    parse_rest(stream, ctx, origin, kind, &oc, first)
}
fn parse_alpha_fn(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let origin = parse_origin(stream, ctx, depth)?;
    if origin.is_none() || !stream.eat(|k| matches!(k, TokenKind::Delim('/'))) {
        return None;
    }
    let oc = origin_ctx(&origin, FnKind::Alpha, ctx, depth);
    let alpha = parse_component(stream, ArgKind::NumberPct, true, &oc)?;
    finish_function(
        FnKind::Alpha,
        origin,
        [Comp::None, Comp::None, Comp::None],
        alpha,
        ctx,
    )
}
fn parse_interpolation(stream: &mut Stream) -> Option<Interpolation> {
    if !stream.try_ident_ci("in") {
        return None;
    }
    let space = ColorSpace::parse(&stream.ident()?)?;
    let mut hue = HueMethod::Shorter;
    if !stream.eat(|k| k == TokenKind::Comma) {
        if !space.is_polar() {
            return None;
        }
        hue = HueMethod::parse(&stream.ident()?)?;
        if !stream.try_ident_ci("hue") || !stream.eat(|k| k == TokenKind::Comma) {
            return None;
        }
    }
    Some(Interpolation { space, hue })
}
fn parse_percentage(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<(f32, bool)> {
    let token = stream.peek()?;
    match token.kind {
        TokenKind::Percentage(value) => {
            if !value.is_finite() || !(0.0..=100.0).contains(&value) {
                return None;
            }
            stream.bump();
            Some((value / 100.0, false))
        }
        // Every other function, such as a nested color, is rejected before its text is copied.
        TokenKind::Function if is_math_function(stream.text(token)) => {
            let (text, _) = stream.take_function()?;
            let none = |_: Channel| -> Option<Option<f32>> { None };
            let channels = CalcChannels {
                get: &none,
                eval: ctx.eval,
                limits: ctx.limits,
                depth,
            };
            match eval_calc_expr(text, ArgKind::PercentageOnly, &channels)? {
                Val::Percentage(p) => Some((p.clamp(0.0, 1.0), true)),
                _ => None,
            }
        }
        _ => None,
    }
}
#[cold]
#[inline(never)]
fn parse_color_mix(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let saved = stream.pos;
    let interp = parse_interpolation(stream).unwrap_or_else(|| {
        stream.pos = saved;
        Interpolation::default_oklab()
    });
    let mut raw: Vec<(SpecifiedColor, Option<(f32, bool)>)> = Vec::new();
    let try_pct = |stream: &mut Stream| -> Option<(f32, bool)> {
        let saved = stream.pos;
        let pct = parse_percentage(stream, ctx, depth);
        let _ = pct.is_none().then(|| stream.pos = saved);
        pct
    };
    loop {
        let mut pct = try_pct(stream);
        let color = parse_color(stream, ctx, depth + 1)?;
        if pct.is_none() {
            pct = try_pct(stream);
        }
        raw.push((color, pct));
        if !stream.eat(|k| k == TokenKind::Comma) {
            break;
        }
    }
    if raw.len() < 2 {
        return None;
    }
    let any_calc = raw.iter().any(|(_, pct)| matches!(pct, Some((_, true))));
    let mut items: Vec<MixItemExpr> = raw
        .into_iter()
        .map(|(color, pct)| MixItemExpr {
            color,
            pct: pct.map(|(v, _)| v),
        })
        .collect();
    let fill = omitted_weight(&items);
    if !any_calc {
        for item in &mut items {
            item.pct.get_or_insert(fill);
        }
        if items
            .iter()
            .map(|item| item.pct.unwrap_or(fill))
            .sum::<f32>()
            == 0.0
        {
            return None;
        }
    }
    let weighted: Option<Vec<(Color, f32)>> = items
        .iter()
        .map(|item| match &item.color {
            SpecifiedColor::Absolute(color) => Some((*color, item.pct.unwrap_or(fill))),
            _ => None,
        })
        .collect();
    if let Some(weighted) = weighted {
        return Some(SpecifiedColor::Absolute(mix_many(
            interp,
            &weighted,
            NORMALIZE_WEIGHTS | RESULT_MODERN,
        )));
    }
    let kind = ExprKind::Mix(Box::new(MixExpr { interp, items }));
    Some(SpecifiedColor::Expr(Box::new(ColorExpr { kind })))
}
#[cold]
#[inline(never)]
fn parse_light_dark(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let light = parse_color(stream, ctx, depth + 1)?;
    if !stream.eat(|k| k == TokenKind::Comma) {
        return None;
    }
    let dark = parse_color(stream, ctx, depth + 1)?;
    let result = if ctx.dark_mode { dark } else { light };
    Some(result)
}
#[cold]
#[inline(never)]
fn parse_contrast(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    match parse_color(stream, ctx, depth + 1)? {
        SpecifiedColor::Absolute(inner) => Some(SpecifiedColor::Absolute(resolve_contrast(&inner))),
        other => {
            let kind = ExprKind::Contrast(Box::new(other));
            Some(SpecifiedColor::Expr(Box::new(ColorExpr { kind })))
        }
    }
}
fn finish_function(
    kind: FnKind,
    origin: Option<SpecifiedColor>,
    comps: [Comp; 3],
    alpha: Comp,
    ctx: &Ctx,
) -> Option<SpecifiedColor> {
    match origin {
        Some(SpecifiedColor::Absolute(color)) => {
            let mut result =
                compute_function(kind, Some(color), &comps, &alpha, ctx.eval, ctx.limits)?;
            result.zero_non_finite_hue();
            Some(SpecifiedColor::Absolute(result))
        }
        None => {
            let result = compute_function(kind, None, &comps, &alpha, ctx.eval, ctx.limits)?;
            Some(SpecifiedColor::Absolute(result.adjust_computed()))
        }
        Some(origin) => Some(finish_relative(kind, origin, comps, alpha)),
    }
}
#[cold]
#[inline(never)]
fn finish_relative(
    kind: FnKind,
    origin: SpecifiedColor,
    comps: [Comp; 3],
    alpha: Comp,
) -> SpecifiedColor {
    let inner = FunctionExpr {
        kind,
        origin,
        comps,
        alpha,
    };
    let kind = ExprKind::Function(Box::new(inner));
    SpecifiedColor::Expr(Box::new(ColorExpr { kind }))
}
fn pct_val(p: f32) -> Val {
    Val::Percentage((f64::from(p) / 100.0) as f32)
}
fn push_calc_number(out: &mut String, value: f32) {
    if value.is_finite() {
        if value == 0.0 && value.is_sign_negative() {
            out.push_str("-0");
        } else {
            push_f32_css(out, value);
        }
    } else if value.is_nan() {
        out.push_str("nan");
    } else if value < 0.0 {
        out.push_str("-infinity");
    } else {
        out.push_str("infinity");
    }
}

fn push_calc_subst(out: &mut String, value: Option<f32>) {
    out.push('(');
    match value {
        Some(v) => push_calc_number(out, v),
        None => out.push('0'),
    }
    out.push(')');
}
fn eval_calc_expr(text: &str, kind: ArgKind, channels: &CalcChannels) -> Option<Val> {
    let substituted = with_tokens(text, channels.limits, |tokens| {
        let mut substituted = String::with_capacity(text.len());
        let mut end = 0usize;
        for token in tokens.iter().filter(|t| t.kind != TokenKind::Eof) {
            let start = token.span.start as usize;
            let stop = token.span.end as usize;
            substituted.push_str(text.get(end..start)?);
            let raw = token.span.slice(text);
            let channel = if token.kind == TokenKind::Ident {
                Channel::from_ident(&unescape_css(raw))
            } else {
                None
            };
            if let Some(ch) = channel {
                let value = (channels.get)(ch)?;
                push_calc_subst(&mut substituted, value);
            } else {
                substituted.push_str(raw);
            }
            end = stop;
        }
        substituted.push_str(text.get(end..)?);
        Some(substituted)
    })?;
    let trimmed = substituted.trim();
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
pub(crate) fn eval_comp(
    comp: &Comp,
    kind: ArgKind,
    channels: &dyn Fn(Channel) -> Option<Option<f32>>,
    kw_zero: bool,
    eval: &EvalContext,
    limits: &StyleLimits,
) -> Option<Option<Val>> {
    Some(match comp {
        Comp::None => None,
        Comp::Number(v) => Some(Val::Number(*v)),
        Comp::Percentage(p) => Some(Val::Percentage(*p)),
        Comp::Angle(d) => Some(Val::Angle(*d)),
        Comp::Keyword(ch) => channels(*ch)?.map_or_else(
            || kw_zero.then_some(Val::Number(0.0)),
            |v| Some(Val::Number(v)),
        ),
        Comp::Calc(text) => Some(eval_calc_expr(
            text,
            kind,
            &CalcChannels {
                get: channels,
                eval,
                limits,
                depth: 0,
            },
        )?),
        Comp::AlphaOmitted => Some(Val::Number(1.0)),
    })
}
#[cfg(test)]
mod fast_path_tests {
    use super::*;

    fn spec(input: &str) -> Option<SpecifiedColor> {
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        parse_specified_color(input, false, &eval, &limits)
    }

    fn assert_parity(input: &str) {
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let fast = parse_specified_color(input, false, &eval, &limits);
        let slow = parse_with_tokenizer(input, false, &eval, &limits, 0);
        assert_eq!(format!("{fast:?}"), format!("{slow:?}"), "input: {input:?}");
    }

    fn resolved(input: &str) -> Color {
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        spec(input)
            .expect("color")
            .resolve(Color::BLACK, &|_| Color::BLACK, &eval, &limits)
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
        assert!(spec("-webkit-focus-ring-color").is_some());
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

    #[test]
    fn every_system_color_has_a_palette_entry() {
        let palette = super::super::SYSTEM_PALETTE;
        assert_eq!(palette.len(), SYSTEM_COLORS.len());
        for name in SYSTEM_COLORS {
            assert!(
                palette.iter().any(|(key, _, _)| *key == name),
                "no palette entry for {name}"
            );
        }
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        for (name, dark, expected) in [
            ("canvas", false, "rgb(255, 255, 255)"),
            ("canvas", true, "rgb(18, 18, 18)"),
            ("buttonface", false, "rgb(239, 239, 239)"),
            ("accentcolor", false, "rgb(0, 117, 255)"),
            ("threedface", true, "rgb(107, 107, 107)"),
            ("highlight", false, "rgb(0, 120, 215)"),
        ] {
            let color = SpecifiedColor::System(name).resolve_with_palette(
                Color::BLACK,
                dark,
                Color::BLACK,
                &eval,
                &limits,
            );
            let mut out = String::new();
            color.write(&mut out);
            assert_eq!(out, expected, "{name} dark={dark}");
        }
    }

    #[test]
    fn non_finite_calc_text() {
        for (value, expected) in [
            (f32::NAN, "nan"),
            (f32::INFINITY, "infinity"),
            (f32::NEG_INFINITY, "-infinity"),
            (-0.0, "-0"),
            (0.0, "0"),
            (1.5, "1.5"),
        ] {
            let mut out = String::new();
            push_calc_number(&mut out, value);
            assert_eq!(out, expected, "value {value}");
        }
        let mut out = String::new();
        push_calc_subst(&mut out, Some(f32::NAN));
        assert_eq!(out, "(nan)");
        out.clear();
        push_calc_subst(&mut out, None);
        assert_eq!(out, "(0)");
    }

    #[test]
    fn color_mix_rejects_one_color_and_zero_percent_sum() {
        assert!(spec("color-mix(in srgb, red)").is_none());
        assert!(spec("color-mix(in srgb, red 0%, blue 0%)").is_none());
        assert!(spec("color-mix(in srgb, red, blue)").is_some());
    }
}
