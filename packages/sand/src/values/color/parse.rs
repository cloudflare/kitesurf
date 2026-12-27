// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Color parsing over the crate tokenizer: CSS Color 4/5 syntax and calc components.
use super::expr::{
    channel_color, compute_function, omitted_weight, resolve_contrast, ArgKind, ColorExpr, Comp,
    ExprKind, FnKind, FunctionExpr, MixExpr, MixItemExpr, Val,
};
use super::mix::{mix_many, HueMethod, Interpolation, NORMALIZE_WEIGHTS, RESULT_MODERN};
use super::super::named_colors::NAMED_COLORS;
use super::{Channel, Color, ColorSpace, SpecifiedColor, MAX_COLOR_DEPTH};
use crate::limits::StyleLimits;
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::{unescape_css, Span, Token, TokenKind};
use crate::values::calc::{
    eval_angle, eval_number, parse_length_or_pct, EvalContext, ResolvedLengthPct,
};
const RGB_MASK: u16 = Channel::R.bit() | Channel::G.bit() | Channel::B.bit() | Channel::Alpha.bit();
const HSL_MASK: u16 = Channel::H.bit() | Channel::S.bit() | Channel::L.bit() | Channel::Alpha.bit();
const HWB_MASK: u16 = Channel::H.bit() | Channel::W.bit() | Channel::B.bit() | Channel::Alpha.bit();
const LAB_MASK: u16 = Channel::L.bit() | Channel::A.bit() | Channel::B.bit() | Channel::Alpha.bit();
const LCH_MASK: u16 = Channel::L.bit() | Channel::C.bit() | Channel::H.bit() | Channel::Alpha.bit();
const XYZ_MASK: u16 = Channel::X.bit() | Channel::Y.bit() | Channel::Z.bit() | Channel::Alpha.bit();
const ALPHA_MASK: u16 = Channel::Alpha.bit();
const SYSTEM_COLORS_LOWER: [&str; 42] = [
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
            t.kind == TokenKind::Ident && crate::ascii::eq_ci(&unescape_css(self.text(t)), word)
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
}
struct OriginCtx<'a> {
    allowed: u16,
    known: bool,
    channels: Option<Color>,
    kw_zero: bool,
    eval: &'a EvalContext,
    limits: &'a StyleLimits,
}
fn allowed_mask(kind: FnKind) -> u16 {
    match kind {
        FnKind::Rgb => RGB_MASK,
        FnKind::Hsl => HSL_MASK,
        FnKind::Hwb => HWB_MASK,
        FnKind::Lab | FnKind::Oklab => LAB_MASK,
        FnKind::Lch | FnKind::Oklch => LCH_MASK,
        FnKind::Alpha => ALPHA_MASK,
        FnKind::Color(space) => {
            if matches!(space, ColorSpace::XyzD50 | ColorSpace::XyzD65) {
                XYZ_MASK
            } else {
                RGB_MASK
            }
        }
    }
}
fn origin_ctx<'a>(origin: &Option<SpecifiedColor>, kind: FnKind, ctx: &Ctx<'a>) -> OriginCtx<'a> {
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
    }
}
pub fn parse_specified_color(
    input: &str,
    dark_mode: bool,
    eval: &EvalContext,
    limits: &StyleLimits,
) -> Option<SpecifiedColor> {
    match fast_color(css_trimmed(input)) {
        FastColor::Parsed(color) => Some(color),
        FastColor::Rejected => None,
        FastColor::Fallback => parse_with_tokenizer(input, dark_mode, eval, limits),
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
    dark_mode: bool,
    eval: &EvalContext,
    limits: &StyleLimits,
) -> Option<SpecifiedColor> {
    with_tokens(input, limits, |tokens, truncated| {
        if truncated {
            return None;
        }
        let ctx = Ctx {
            dark_mode,
            eval,
            limits,
        };
        let mut stream = Stream::new(input, tokens);
        let color = parse_color(&mut stream, &ctx, 0)?;
        stream.at_end().then_some(color)
    })
}
fn parse_color(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    if depth > MAX_COLOR_DEPTH {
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
            stream.bump();
            let name = unescape_css(stream.text(token));
            parse_keyword(&name)
        }
        TokenKind::Function => parse_function(stream, ctx, depth),
        _ => None,
    }
}
fn parse_function(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let raw = stream.peek()?;
    let name = unescape_css(stream.text(raw).strip_suffix('(')?).to_ascii_lowercase();
    let (_, body_tokens) = stream.take_function()?;
    let mut body = Stream::new(stream.src, body_tokens);
    let color = match name.as_str() {
        "rgb" | "rgba" => parse_rgb(&mut body, ctx, depth),
        "hsl" | "hsla" => parse_hsl(&mut body, ctx, depth),
        _ => parse_cold_function(&name, &mut body, ctx, depth),
    }?;
    body.at_end().then_some(color)
}
#[cold]
#[inline(never)]
fn parse_cold_function(
    name: &str,
    body: &mut Stream,
    ctx: &Ctx,
    depth: u8,
) -> Option<SpecifiedColor> {
    match name {
        "hwb" => parse_simple_fn(body, ctx, depth, FnKind::Hwb),
        "lab" => parse_simple_fn(body, ctx, depth, FnKind::Lab),
        "lch" => parse_simple_fn(body, ctx, depth, FnKind::Lch),
        "oklab" => parse_simple_fn(body, ctx, depth, FnKind::Oklab),
        "oklch" => parse_simple_fn(body, ctx, depth, FnKind::Oklch),
        "color" => parse_color_fn(body, ctx, depth),
        "alpha" => parse_alpha_fn(body, ctx, depth),
        "color-mix" => parse_color_mix(body, ctx, depth),
        "light-dark" => parse_light_dark(body, ctx, depth),
        "contrast-color" => parse_contrast(body, ctx, depth),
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
fn cmp_ascii_lower(entry_lower: &str, input: &str) -> std::cmp::Ordering {
    entry_lower
        .bytes()
        .cmp(input.bytes().map(|b| b.to_ascii_lowercase()))
}
fn parse_keyword(name: &str) -> Option<SpecifiedColor> {
    keyword_color(name)
}
fn keyword_color(name: &str) -> Option<SpecifiedColor> {
    if crate::ascii::eq_ci(name, "transparent") {
        return Some(SpecifiedColor::Absolute(
            Color::TRANSPARENT_BLACK.adjust_computed(),
        ));
    }
    if crate::ascii::eq_ci(name, "currentcolor") {
        return Some(SpecifiedColor::CurrentColor);
    }
    if let Ok(index) = NAMED_COLORS.binary_search_by(|(n, _)| cmp_ascii_lower(n, name)) {
        let hex = NAMED_COLORS.get(index)?.1;
        let color = Color::srgb_legacy((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 1.0);
        return Some(SpecifiedColor::Absolute(color.adjust_computed()));
    }
    if let Ok(index) = SYSTEM_COLORS_LOWER.binary_search_by(|n| cmp_ascii_lower(n, name)) {
        if let Some(system) = SYSTEM_COLORS_LOWER.get(index) {
            return Some(SpecifiedColor::System(system));
        }
    }
    None
}
fn angle_degrees(value: f32, unit: &str) -> Option<f32> {
    ANGLE_UNITS
        .iter()
        .find_map(|&(name, factor)| crate::ascii::eq_ci(unit, name).then_some(value * factor))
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
    let get = |ch: Channel| -> Option<Option<f32>> {
        if oc.known {
            oc.channels?.get_channel(ch).ok()
        } else {
            (oc.allowed & ch.bit() != 0).then_some(Some(0.0))
        }
    };
    let channels = CalcChannels {
        get: &get,
        eval: oc.eval,
        limits: oc.limits,
    };
    let val = eval_calc_expr(text, kind, &channels)?;
    if !kind_accepts(kind, val) {
        return None;
    }
    Some(if oc.known {
        checked_val(kind, val)?
    } else {
        Comp::Calc(text.to_string())
    })
}
fn parse_component(s: &mut Stream, kind: ArgKind, none: bool, oc: &OriginCtx) -> Option<Comp> {
    let token = s.peek()?;
    match token.kind {
        TokenKind::Ident => {
            s.bump();
            let ident = unescape_css(s.text(token));
            if crate::ascii::eq_ci(&ident, "none") {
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
fn parse_legacy_tail(stream: &mut Stream, ctx: &Ctx, kind: FnKind) -> Option<Comp> {
    let legacy = origin_ctx(&None, kind, ctx);
    if stream.eat(|k| k == TokenKind::Comma) {
        parse_component(stream, ArgKind::NumberPct, false, &legacy)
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
fn parse_rgb(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let origin = parse_origin(stream, ctx, depth)?;
    let oc = origin_ctx(&origin, FnKind::Rgb, ctx);
    let first = parse_component(stream, ArgKind::NumberPct, true, &oc)?;
    if origin.is_none() && !matches!(first, Comp::None) && stream.eat(|k| k == TokenKind::Comma) {
        let first_val = match &first {
            Comp::Number(v) => Val::Number(*v),
            Comp::Percentage(p) => Val::Percentage(*p),
            _ => return None,
        };
        let kind = if matches!(first_val, Val::Percentage(_)) {
            ArgKind::PercentageOnly
        } else {
            ArgKind::NumberOnly
        };
        let legacy = origin_ctx(&None, FnKind::Rgb, ctx);
        let green = parse_component(stream, kind, false, &legacy)?;
        if !stream.eat(|k| k == TokenKind::Comma) {
            return None;
        }
        let blue = parse_component(stream, kind, false, &legacy)?;
        let alpha = parse_legacy_tail(stream, ctx, FnKind::Rgb)?;
        return finish_function(FnKind::Rgb, None, [first, green, blue], alpha, ctx);
    }
    parse_rest(stream, ctx, origin, FnKind::Rgb, &oc, first)
}
fn parse_hsl(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let origin = parse_origin(stream, ctx, depth)?;
    let oc = origin_ctx(&origin, FnKind::Hsl, ctx);
    let first = parse_component(stream, ArgKind::NumberAngle, true, &oc)?;
    if origin.is_none() && !matches!(first, Comp::None) && stream.eat(|k| k == TokenKind::Comma) {
        let legacy = origin_ctx(&None, FnKind::Hsl, ctx);
        let saturation = parse_component(stream, ArgKind::PercentageOnly, false, &legacy)?;
        if !stream.eat(|k| k == TokenKind::Comma) {
            return None;
        }
        let lightness = parse_component(stream, ArgKind::PercentageOnly, false, &legacy)?;
        let alpha = parse_legacy_tail(stream, ctx, FnKind::Hsl)?;
        return finish_function(
            FnKind::Hsl,
            None,
            [first, saturation, lightness],
            alpha,
            ctx,
        );
    }
    parse_rest(stream, ctx, origin, FnKind::Hsl, &oc, first)
}
fn parse_simple_fn(
    stream: &mut Stream,
    ctx: &Ctx,
    depth: u8,
    kind: FnKind,
) -> Option<SpecifiedColor> {
    let origin = parse_origin(stream, ctx, depth)?;
    let oc = origin_ctx(&origin, kind, ctx);
    let first = parse_component(stream, kind.comp_kind(0), true, &oc)?;
    parse_rest(stream, ctx, origin, kind, &oc, first)
}
fn parse_color_fn(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let origin = parse_origin(stream, ctx, depth)?;
    let space_token = stream.bump()?;
    if space_token.kind != TokenKind::Ident {
        return None;
    }
    let space = ColorSpace::parse_predefined(&unescape_css(stream.text(space_token)))?;
    let kind = FnKind::Color(space);
    let oc = origin_ctx(&origin, kind, ctx);
    let first = parse_component(stream, ArgKind::NumberPct, true, &oc)?;
    parse_rest(stream, ctx, origin, kind, &oc, first)
}
fn parse_alpha_fn(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let origin = parse_origin(stream, ctx, depth)?;
    if origin.is_none() || !stream.eat(|k| matches!(k, TokenKind::Delim('/'))) {
        return None;
    }
    let oc = origin_ctx(&origin, FnKind::Alpha, ctx);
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
    let space_token = stream.bump()?;
    if space_token.kind != TokenKind::Ident {
        return None;
    }
    let space = ColorSpace::parse(&unescape_css(stream.text(space_token)))?;
    let mut hue = HueMethod::Shorter;
    if !stream.eat(|k| k == TokenKind::Comma) {
        if !space.is_polar() {
            return None;
        }
        let method_token = stream.bump()?;
        if method_token.kind != TokenKind::Ident {
            return None;
        }
        hue = HueMethod::parse(&unescape_css(stream.text(method_token)))?;
        let hue_token = stream.bump()?;
        let is_hue = hue_token.kind == TokenKind::Ident
            && crate::ascii::eq_ci(&unescape_css(stream.text(hue_token)), "hue");
        if !is_hue {
            return None;
        }
        if !stream.eat(|k| k == TokenKind::Comma) {
            return None;
        }
    }
    Some(Interpolation { space, hue })
}
fn parse_percentage(stream: &mut Stream, ctx: &Ctx) -> Option<(f32, bool)> {
    let token = stream.peek()?;
    match token.kind {
        TokenKind::Percentage(value) => {
            if !value.is_finite() || !(0.0..=100.0).contains(&value) {
                return None;
            }
            stream.bump();
            Some((value / 100.0, false))
        }
        TokenKind::Function => {
            let (text, _) = stream.take_function()?;
            let none = |_: Channel| -> Option<Option<f32>> { None };
            let channels = CalcChannels {
                get: &none,
                eval: ctx.eval,
                limits: ctx.limits,
            };
            match eval_calc_expr(text, ArgKind::PercentageOnly, &channels)? {
                Val::Percentage(p) => Some((p.clamp(0.0, 1.0), true)),
                _ => None,
            }
        }
        _ => None,
    }
}
fn parse_color_mix(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let saved = stream.pos;
    let interp = parse_interpolation(stream).unwrap_or_else(|| {
        stream.pos = saved;
        Interpolation::default_oklab()
    });
    let max_items = ctx.limits.max_calc_nodes.max(1);
    let mut raw: Vec<(SpecifiedColor, Option<(f32, bool)>)> = Vec::new();
    let try_pct = |stream: &mut Stream| -> Option<(f32, bool)> {
        let saved = stream.pos;
        let pct = parse_percentage(stream, ctx);
        let _ = pct.is_none().then(|| stream.pos = saved);
        pct
    };
    loop {
        let mut pct = try_pct(stream);
        let color = parse_color(stream, ctx, depth + 1)?;
        if pct.is_none() {
            pct = try_pct(stream);
        }
        if raw.len() >= max_items {
            return None;
        }
        raw.push((color, pct));
        if !stream.eat(|k| k == TokenKind::Comma) {
            break;
        }
    }
    let any_calc = raw.iter().any(|(_, pct)| matches!(pct, Some((_, true))));
    let sum: f32 = raw.iter().filter_map(|(_, p)| (*p).map(|(v, _)| v)).sum();
    let missing = raw.iter().filter(|(_, p)| p.is_none()).count();
    let default = (!any_calc && missing > 0).then_some((1.0 - sum) / missing as f32);
    let items: Vec<MixItemExpr> = raw
        .into_iter()
        .map(|(color, pct)| MixItemExpr {
            color,
            pct: pct.map(|(v, _)| v).or(default),
        })
        .collect();
    let all_absolute = items
        .iter()
        .all(|item| matches!(&item.color, SpecifiedColor::Absolute(_)));
    if !all_absolute {
        let kind = ExprKind::Mix(Box::new(MixExpr { interp, items }));
        return Some(SpecifiedColor::Expr(Box::new(ColorExpr { kind })));
    }
    let fill = omitted_weight(&items)?;
    let weighted: Vec<(Color, f32)> = items
        .iter()
        .filter_map(|item| match &item.color {
            SpecifiedColor::Absolute(color) => Some((*color, item.pct.unwrap_or(fill))),
            _ => None,
        })
        .collect();
    (weighted.len() == items.len()).then(|| {
        SpecifiedColor::Absolute(mix_many(
            interp,
            &weighted,
            NORMALIZE_WEIGHTS | RESULT_MODERN,
        ))
    })
}
fn parse_light_dark(stream: &mut Stream, ctx: &Ctx, depth: u8) -> Option<SpecifiedColor> {
    let light = parse_color(stream, ctx, depth + 1)?;
    if !stream.eat(|k| k == TokenKind::Comma) {
        return None;
    }
    let dark = parse_color(stream, ctx, depth + 1)?;
    let result = if ctx.dark_mode { dark } else { light };
    Some(result)
}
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
fn calc_number(value: f32) -> String {
    if value.is_finite() {
        value.to_string()
    } else if value.is_nan() {
        "nan".to_string()
    } else if value < 0.0 {
        "-infinity".to_string()
    } else {
        "infinity".to_string()
    }
}

fn push_calc_subst(out: &mut String, value: Option<f32>) {
    out.push('(');
    match value {
        Some(v) => out.push_str(&calc_number(v)),
        None => out.push('0'),
    }
    out.push(')');
}
fn eval_calc_expr(text: &str, kind: ArgKind, channels: &CalcChannels) -> Option<Val> {
    let substituted = with_tokens(text, channels.limits, |tokens, truncated| {
        if truncated {
            return None;
        }
        let mut substituted = String::with_capacity(text.len());
        let mut end = 0usize;
        for token in tokens.iter().filter(|t| t.kind != TokenKind::Eof) {
            let start = token.span.start as usize;
            let stop = token.span.end as usize;
            substituted.push_str(text.get(end..start)?);
            let raw = token.span.slice(text);
            let replacement = if token.kind == TokenKind::Ident {
                if let Some(ch) = Channel::from_ident(&unescape_css(raw)) {
                    let value = (channels.get)(ch)?;
                    let mut formatted = String::new();
                    push_calc_subst(&mut formatted, value);
                    Some(formatted)
                } else {
                    None
                }
            } else {
                None
            };
            substituted.push_str(replacement.as_deref().unwrap_or(raw));
            end = stop;
        }
        substituted.push_str(text.get(end..)?);
        Some(substituted)
    })?;
    let trimmed = substituted.trim();
    if crate::ascii::eq_ci(trimmed, "calc(infinity)") {
        return Some(Val::Number(f32::INFINITY));
    }
    if crate::ascii::eq_ci(trimmed, "calc(-infinity)") {
        return Some(Val::Number(f32::NEG_INFINITY));
    }
    match kind {
        ArgKind::NumberAngle => eval_angle(trimmed, channels.eval, channels.limits)
            .map(|d| Val::Angle(d as f32))
            .or_else(|| {
                eval_number(trimmed, channels.eval, channels.limits).map(|v| Val::Number(v as f32))
            }),
        ArgKind::PercentageOnly => {
            match parse_length_or_pct(trimmed, channels.eval, channels.limits)? {
                ResolvedLengthPct::Pct(p) => Some(pct_val(p)),
                ResolvedLengthPct::Calc { px: 0.0, pct } => Some(pct_val(pct)),
                _ => None,
            }
        }
        ArgKind::NumberOnly => {
            eval_number(trimmed, channels.eval, channels.limits).map(|v| Val::Number(v as f32))
        }
        ArgKind::NumberPct => match parse_length_or_pct(trimmed, channels.eval, channels.limits) {
            Some(ResolvedLengthPct::Pct(p)) => Some(pct_val(p)),
            Some(ResolvedLengthPct::Calc { px: 0.0, pct }) => Some(pct_val(pct)),
            Some(ResolvedLengthPct::Calc { px, .. }) => Some(Val::Number(px)),
            Some(ResolvedLengthPct::Px(px)) => Some(Val::Number(px)),
            None => {
                eval_number(trimmed, channels.eval, channels.limits).map(|v| Val::Number(v as f32))
            }
        },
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
        let slow = parse_with_tokenizer(input, false, &eval, &limits);
        assert_eq!(format!("{fast:?}"), format!("{slow:?}"), "input: {input:?}");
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
        assert!(SYSTEM_COLORS_LOWER.windows(2).all(|w| w[0] < w[1]));
        let mut expected: Vec<&str> = SYSTEMS.split_ascii_whitespace().collect();
        expected.sort_unstable();
        assert_eq!(&expected[..], &SYSTEM_COLORS_LOWER[..]);
    }
}
