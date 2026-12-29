// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Position parsing and the shared token, length and angle helpers.

use crate::inline_vec::InlineVec;
use crate::computed::types::{finite, keyword_enum, LengthPct};
use crate::computed::StylePool;
use crate::values::calc::{
    eval_angle_at_depth, parse_css_number, parse_length_or_pct_at_depth, parse_length_or_pct_tree,
    strip_suffix_ci, CalcLength, CalcNode, EvalContext, ResolvedLengthPct,
};
use crate::limits::StyleLimits;
use crate::syntax::TokenKind;

#[derive(Clone, Copy)]
pub(crate) enum Sep {
    Comma,
    Whitespace,
}
/// True when `byte` is the separator selected by `COMMA`.
#[inline(always)]
fn is_sep<const COMMA: bool>(byte: u8) -> bool {
    if COMMA {
        byte == b','
    } else {
        byte.is_ascii_whitespace()
    }
}

#[cfg(test)]
impl Sep {
    fn hit(self, byte: u8) -> bool {
        match self {
            Sep::Comma => byte == b',',
            Sep::Whitespace => byte.is_ascii_whitespace(),
        }
    }
}

#[inline(always)]
fn has_byte(word: u64, byte: u8) -> u64 {
    let x = word ^ (0x0101_0101_0101_0101u64.wrapping_mul(byte as u64));
    x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080
}

/// Nonzero when some byte of `word` may be `<= bound`; false positives only.
#[inline(always)]
fn has_byte_le(word: u64, bound: u8) -> u64 {
    let x = word.wrapping_sub(0x0101_0101_0101_0101u64.wrapping_mul(bound as u64));
    x & !word & 0x8080_8080_8080_8080
}

/// Advances `i` over 8-byte chunks holding none of `stops`.
#[inline]
fn skip_plain<const N: usize>(bytes: &[u8], mut i: usize, stops: [u8; N]) -> usize {
    for chunk in bytes.get(i..).unwrap_or(&[]).chunks_exact(8) {
        let Ok(word) = <[u8; 8]>::try_from(chunk) else {
            break;
        };
        let w = u64::from_ne_bytes(word);
        if stops.iter().any(|&stop| has_byte(w, stop) != 0) {
            break;
        }
        i += 8;
    }
    i
}

/// Advances `i` over 8-byte chunks with no control byte, paren, quote or escape.
#[inline]
fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    for chunk in bytes.get(i..).unwrap_or(&[]).chunks_exact(8) {
        let Ok(word) = <[u8; 8]>::try_from(chunk) else {
            break;
        };
        let w = u64::from_ne_bytes(word);
        let nested = has_byte(w, b'(')
            | has_byte(w, b')')
            | has_byte(w, b'"')
            | has_byte(w, b'\'')
            | has_byte(w, b'\\');
        if (has_byte_le(w, 0x21) | nested) != 0 {
            break;
        }
        i += 8;
    }
    i
}

/// Advances `i` over 8-byte chunks with no `COMMA` separator, paren, quote or escape.
#[inline]
fn skip_flat<const COMMA: bool>(bytes: &[u8], i: usize) -> usize {
    if COMMA {
        skip_plain(bytes, i, *b",()\"'\\")
    } else {
        skip_ws(bytes, i)
    }
}

/// True for bytes that need the quoted and depth-aware scanner.
#[inline(always)]
fn needs_nested(byte: u8) -> bool {
    matches!(byte, b'(' | b')' | b'"' | b'\'' | b'\\')
}

/// Index just past the string or the escape that starts at `i`.
fn skip_quoted(bytes: &[u8], i: usize) -> usize {
    crate::syntax::fast_scan::skip_opaque(bytes, i, bytes.len()).unwrap_or(i + 1)
}

/// Emits `start..end` when a token was opened, else an empty token if kept.
#[inline(always)]
fn emit<'a>(
    input: &'a str,
    start: Option<usize>,
    end: usize,
    keep_empty: bool,
    out: &mut InlineVec<&'a str, 4>,
) {
    if let Some(begin) = start {
        out.extend(input.get(begin..end));
    } else if keep_empty {
        out.push("");
    }
}

/// Splits on `COMMA`'s separator; true means the quoted/depth scanner is needed.
#[inline]
fn split_flat<'a, const COMMA: bool>(
    input: &'a str,
    keep_empty: bool,
    out: &mut InlineVec<&'a str, 4>,
) -> Option<bool> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let (mut i, mut start) = (0usize, None);
    while i < len {
        let Some(&byte) = bytes.get(i) else {
            break;
        };
        if needs_nested(byte) {
            return Some(true);
        }
        if is_sep::<COMMA>(byte) {
            emit(input, start.take(), i, keep_empty, out);
            i += 1;
            continue;
        }
        let run_start = i;
        if len - i >= 8 {
            i = skip_flat::<COMMA>(bytes, i);
        }
        if i == run_start {
            i += 1;
            while i < len {
                let Some(&byte) = bytes.get(i) else {
                    break;
                };
                if needs_nested(byte) {
                    return Some(true);
                }
                if is_sep::<COMMA>(byte) {
                    break;
                }
                i += 1;
            }
        }
        start.get_or_insert(run_start);
    }
    emit(input, start, len, keep_empty, out);
    Some(false)
}

/// Depth-aware split; only reached when the input holds a paren, quote or escape.
#[cold]
#[inline(never)]
fn split_nested<'a, const COMMA: bool>(
    input: &'a str,
    max_depth: usize,
    keep_empty: bool,
    out: &mut InlineVec<&'a str, 4>,
) -> Option<()> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let (mut i, mut depth, mut start) = (0usize, 0usize, None);
    while i < len {
        let Some(&byte) = bytes.get(i) else {
            break;
        };
        if byte == b'(' {
            depth += 1;
            if depth > max_depth {
                return None;
            }
            start.get_or_insert(i);
            i += 1;
        } else if byte == b')' {
            depth = depth.checked_sub(1)?;
            start.get_or_insert(i);
            i += 1;
        } else if depth == 0 && is_sep::<COMMA>(byte) {
            emit(input, start.take(), i, keep_empty, out);
            i += 1;
        } else {
            start.get_or_insert(i);
            i = if matches!(byte, b'"' | b'\'' | b'\\') {
                skip_quoted(bytes, i)
            } else if depth > 0 {
                skip_plain(bytes, i, *b"()\"'\\").max(i + 1)
            } else {
                i + 1
            };
        }
    }
    if depth != 0 {
        return None;
    }
    emit(input, start, len, keep_empty, out);
    Some(())
}

pub(crate) fn split_tokens<'a>(
    input: &'a str,
    sep: Sep,
    limits: &StyleLimits,
    keep_empty: bool,
) -> Option<InlineVec<&'a str, 4>> {
    #[cfg(test)]
    crate::test_support::bump_work(input.len());
    let mut out = InlineVec::new();
    let paren = if matches!(sep, Sep::Comma) {
        split_flat::<true>(input, keep_empty, &mut out)?
    } else {
        split_flat::<false>(input, keep_empty, &mut out)?
    };
    if paren {
        out.clear();
        let max_depth = usize::from(limits.max_nesting_depth);
        if matches!(sep, Sep::Comma) {
            split_nested::<true>(input, max_depth, keep_empty, &mut out)?;
        } else {
            split_nested::<false>(input, max_depth, keep_empty, &mut out)?;
        }
    }
    Some(out)
}

pub(crate) fn clip_tokens<'a>(
    input: &'a str,
    limits: &StyleLimits,
) -> Option<InlineVec<&'a str, 8>> {
    let max_depth = usize::from(limits.max_nesting_depth);
    let mut out = InlineVec::new();
    for token in split_tokens(input, Sep::Whitespace, limits, false)? {
        let (mut depth, mut start) = (0usize, 0usize);
        let mut i = 0usize;
        while let Some(&byte) = token.as_bytes().get(i) {
            if matches!(byte, b'"' | b'\'' | b'\\') {
                i = skip_quoted(token.as_bytes(), i);
                continue;
            }
            depth = match byte {
                b'(' => depth + 1,
                b')' => depth.checked_sub(1)?,
                _ => depth,
            };
            (depth <= max_depth).then_some(())?;
            if byte == b'/' && depth == 0 {
                if start < i {
                    out.push(token.get(start..i)?);
                }
                out.push("/");
                start = i + 1;
            }
            i += 1;
        }
        if start < token.len() {
            out.push(token.get(start..)?);
        }
    }
    Some(out)
}

pub(crate) fn single_arg<'a>(args: &'a str, limits: &StyleLimits) -> Option<&'a str> {
    let parts = split_tokens(args, Sep::Comma, limits, true)?;
    match parts.as_slice() {
        [value] if !value.trim_ascii().is_empty() => Some(*value),
        _ => None,
    }
}

pub(crate) fn finite_f32(value: f64) -> Option<f32> {
    let n = value as f32;
    n.is_finite().then_some(n)
}
pub(crate) fn parse_angle_deg(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    parse_angle_deg_at_depth(input, ctx, limits, 0)
}

pub(crate) fn parse_angle_deg_at_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    depth: usize,
) -> Option<f32> {
    let s = input.trim_ascii();
    if s.contains('(') {
        return finite_f32(eval_angle_at_depth(s, ctx, limits, depth)?);
    }
    for (unit, factor) in [
        ("deg", 1.0),
        ("grad", 0.9),
        ("rad", 180.0 / std::f32::consts::PI),
        ("turn", 360.0),
    ] {
        if let Some(number) = strip_suffix_ci(s, unit) {
            let value = parse_css_number(number)? as f32 * factor;
            return value.is_finite().then_some(value);
        }
    }
    crate::ascii::parse_css_f32(s).filter(|v| *v == 0.0)
}

pub(crate) fn parse_px_length(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    parse_px_length_at_depth(input, ctx, limits, 0)
}

pub(crate) fn parse_px_length_at_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    depth: usize,
) -> Option<f32> {
    let value = match parse_length_or_pct_at_depth(input.trim_ascii(), ctx, limits, depth)? {
        ResolvedLengthPct::Px(px) => px,
        ResolvedLengthPct::Calc { px, pct: 0.0 } => px,
        _ => return None,
    };
    value.is_finite().then_some(value)
}

pub(crate) fn parse_px_nonneg(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    parse_px_nonneg_at_depth(input, ctx, limits, 0)
}

pub(crate) fn parse_px_nonneg_at_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    depth: usize,
) -> Option<f32> {
    let s = input.trim_ascii();
    let value = parse_px_length_at_depth(s, ctx, limits, depth)?;
    if value < 0.0 {
        return s.contains('(').then_some(0.0);
    }
    Some(value)
}

/// Decoded URL text of one `url(...)` token. Escapes are decoded once here, so every
/// writer re-escapes the canonical text exactly once.
pub(crate) fn parse_url(token: &str) -> Option<String> {
    let s = token.trim_ascii();
    crate::ascii::eq_ci(s.get(..4)?, "url(").then_some(())?;
    crate::syntax::tokenizer::with_tokens(s, &StyleLimits::default(), |tokens| {
        let mut parts = tokens.iter().filter(|t| t.kind != TokenKind::Whitespace);
        let head = *parts.next()?;
        let next = *parts.next()?;
        if head.kind == TokenKind::Url
            && next.kind == TokenKind::Eof
            && parts.next().is_none()
            && head.span.start == 0
            && head.span.end as usize == s.len()
        {
            let body = if crate::properties::ext::syntax::closed_by(s, b')') {
                s.get(4..s.len().checked_sub(1)?)?
            } else {
                s.get(4..)?
            };
            let inner = super::bg_filters::trim_unescaped_end(body.trim_ascii_start());
            return Some(crate::syntax::unescape_css(inner).into_owned());
        }
        let close = *parts.next()?;
        let eof = *parts.next()?;
        let quoted = head.kind == TokenKind::Function
            && next.kind == TokenKind::String
            && close.kind == TokenKind::RParen
            && eof.kind == TokenKind::Eof
            && parts.next().is_none()
            && head.span.start == 0
            && close.span.end as usize == s.len();
        if !quoted {
            return None;
        }
        let raw = next.span.slice(s);
        let text = raw.get(1..raw.len().checked_sub(1)?)?;
        Some(crate::syntax::unescape_css(text).into_owned())
    })
}

pub(crate) fn function(token: &str) -> Option<(&str, &str)> {
    let open = token.find('(')?;
    let name = token.get(..open)?.trim_ascii_start();
    let args = token.get(open + 1..)?.strip_suffix(')')?;
    (!name.is_empty() && !name.bytes().any(|b| b.is_ascii_whitespace())).then_some((name, args))
}

keyword_enum! {
    RaySize {
        ClosestSide => "closest-side", ClosestCorner => "closest-corner",
        FarthestSide => "farthest-side", FarthestCorner => "farthest-corner", Sides => "sides",
    }
}
struct Env<'a>(&'a EvalContext, &'a StyleLimits);
fn simplify_length(px: f32, pct: f32) -> LengthPct {
    if pct == 0.0 {
        LengthPct::Px(px)
    } else if px == 0.0 {
        LengthPct::Pct(pct)
    } else {
        LengthPct::Calc { px, pct }
    }
}
#[inline(never)]
fn hundred_minus(values: &[LengthPct], pool: &mut StylePool) -> LengthPct {
    let (mut px, mut pct, mut exprs) = (0.0f32, 100.0f32, Vec::new());
    for value in values {
        match *value {
            LengthPct::Px(v) => px -= v,
            LengthPct::Pct(v) => pct -= v,
            LengthPct::Calc { px: x, pct: y } => {
                px -= x;
                pct -= y;
            }
            LengthPct::Expr(id) => {
                let node = pool.calc_expr(id).clone();
                exprs.push(CalcNode::Scale {
                    factor: -1.0,
                    child: Box::new(node),
                });
            }
        }
    }
    let (px, pct) = (finite(px), finite(pct));
    if exprs.is_empty() {
        if px == 0.0
            && pct == 0.0
            && values
                .iter()
                .any(|v| matches!(v, LengthPct::Pct(_) | LengthPct::Calc { .. }))
        {
            return LengthPct::Pct(0.0);
        }
        return simplify_length(px, pct);
    }
    let mut parts = vec![CalcNode::Linear { px, pct }];
    parts.extend(exprs);
    LengthPct::Expr(pool.intern_calc_expr(CalcNode::Sum(parts)))
}
fn clamp_nonneg(value: f32, nonneg: bool, reject_neg: bool) -> Option<f32> {
    if nonneg && value < 0.0 && reject_neg {
        return None;
    }
    Some(if nonneg { value.max(0.0) } else { value })
}
#[inline(never)]
fn clip_length(token: &str, env: &Env, pool: &mut StylePool, nonneg: bool) -> Option<LengthPct> {
    let s = token.trim_ascii();
    if s == "0" || s == "-0" {
        return Some(LengthPct::Px(0.0));
    }
    let reject_neg = !nonneg || !s.contains('(');
    match parse_length_or_pct_tree(s, env.0, env.1)? {
        CalcLength::Px(px) if px.is_finite() => {
            Some(LengthPct::Px(clamp_nonneg(px, nonneg, reject_neg)?))
        }
        CalcLength::Pct(pct) if pct.is_finite() => {
            Some(LengthPct::Pct(clamp_nonneg(pct, nonneg, reject_neg)?))
        }
        CalcLength::Calc { px, pct } if px.is_finite() && pct.is_finite() => {
            Some(LengthPct::Calc { px, pct })
        }
        CalcLength::Expr(node) => Some(LengthPct::Expr(pool.intern_calc_expr(node))),
        _ => None,
    }
}
fn match_keyword<T: Copy>(token: &str, words: &[(&str, T)]) -> Option<T> {
    words
        .iter()
        .find(|(name, _)| crate::ascii::eq_ci(token, name))
        .map(|(_, value)| *value)
}
fn take_lp(tokens: &[&str], idx: &mut usize, env: &Env, pool: &mut StylePool) -> Option<LengthPct> {
    let value = clip_length(tokens.get(*idx)?, env, pool, false)?;
    *idx += 1;
    Some(value)
}
const SIDE_ONLY: [[(&str, bool); 2]; 2] = [
    [("left", false), ("right", true)],
    [("top", false), ("bottom", true)],
];
fn parse_side_only(tokens: &[&str], idx: &mut usize, horizontal: bool) -> Option<bool> {
    let end = match_keyword(tokens.get(*idx)?, SIDE_ONLY.get(usize::from(!horizontal))?)?;
    *idx += 1;
    Some(end)
}
fn parse_side_keyword(
    tokens: &[&str],
    idx: &mut usize,
    horizontal: bool,
    env: &Env,
    pool: &mut StylePool,
) -> Option<PosComp> {
    let end = parse_side_only(tokens, idx, horizontal)?;
    Some(PosComp::Side(end, take_lp(tokens, idx, env, pool)))
}
#[derive(Clone, Copy)]
enum PosComp {
    Center,
    Len(LengthPct),
    Side(bool, Option<LengthPct>),
}
fn parse_pos_comp(
    tokens: &[&str],
    idx: &mut usize,
    horizontal: bool,
    env: &Env,
    pool: &mut StylePool,
) -> Option<PosComp> {
    let token = *tokens.get(*idx)?;
    if crate::ascii::eq_ci(token, "center") {
        *idx += 1;
        return Some(PosComp::Center);
    }
    if let Some(value) = clip_length(token, env, pool, false) {
        *idx += 1;
        return Some(PosComp::Len(value));
    }
    parse_side_keyword(tokens, idx, horizontal, env, pool)
}
fn pos_computed(comp: PosComp, pool: &mut StylePool) -> LengthPct {
    match comp {
        PosComp::Center => LengthPct::Pct(50.0),
        PosComp::Len(v) => v,
        PosComp::Side(false, None) => LengthPct::Pct(0.0),
        PosComp::Side(true, None) => LengthPct::Pct(100.0),
        PosComp::Side(false, Some(v)) => v,
        PosComp::Side(true, Some(v)) => hundred_minus(&[v], pool),
    }
}
fn parse_position_used(
    tokens: &[&str],
    env: &Env,
    pool: &mut StylePool,
) -> Option<(LengthPct, LengthPct, usize)> {
    let mut idx = 0;
    let (x, y) = match parse_pos_comp(tokens, &mut idx, true, env, pool) {
        Some(PosComp::Center) => {
            let save = idx;
            if let Some(second) = parse_pos_comp(tokens, &mut idx, false, env, pool) {
                (PosComp::Center, second)
            } else {
                idx = save;
                (
                    parse_pos_comp(tokens, &mut idx, true, env, pool).unwrap_or(PosComp::Center),
                    PosComp::Center,
                )
            }
        }
        Some(PosComp::Side(end, lp)) => {
            let save = idx;
            if tokens
                .get(idx)
                .is_some_and(|t| crate::ascii::eq_ci(t, "center"))
            {
                idx += 1;
                (PosComp::Side(end, lp), PosComp::Center)
            } else if let Some(y_side) = parse_side_keyword(tokens, &mut idx, false, env, pool) {
                (PosComp::Side(end, lp), y_side)
            } else {
                idx = save;
                (
                    PosComp::Side(end, None),
                    lp.map_or(PosComp::Center, PosComp::Len),
                )
            }
        }
        Some(PosComp::Len(value)) => {
            let save = idx;
            if let Some(y_side) = parse_side_keyword(tokens, &mut idx, false, env, pool) {
                (PosComp::Len(value), y_side)
            } else {
                idx = save;
                if let Some(y) = take_lp(tokens, &mut idx, env, pool) {
                    (PosComp::Len(value), PosComp::Len(y))
                } else {
                    if tokens
                        .get(idx)
                        .is_some_and(|t| crate::ascii::eq_ci(t, "center"))
                    {
                        idx += 1;
                    }
                    (PosComp::Len(value), PosComp::Center)
                }
            }
        }
        None => {
            idx = 0;
            let y_end = parse_side_only(tokens, &mut idx, false)?;
            let save = idx;
            let y_lp = take_lp(tokens, &mut idx, env, pool);
            if let Some(x_end) = parse_side_only(tokens, &mut idx, true) {
                (
                    PosComp::Side(x_end, take_lp(tokens, &mut idx, env, pool)),
                    PosComp::Side(y_end, y_lp),
                )
            } else if tokens
                .get(idx)
                .is_some_and(|t| crate::ascii::eq_ci(t, "center"))
            {
                idx += 1;
                (PosComp::Center, PosComp::Side(y_end, y_lp))
            } else {
                idx = save;
                (PosComp::Center, PosComp::Side(y_end, None))
            }
        }
    };
    Some((pos_computed(x, pool), pos_computed(y, pool), idx))
}
fn parse_position_tokens(
    tokens: &[&str],
    env: &Env,
    pool: &mut StylePool,
) -> Option<(LengthPct, LengthPct)> {
    let (x, y, used) = parse_position_used(tokens, env, pool)?;
    (used == tokens.len()).then_some((x, y))
}
pub fn parse_position(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<(LengthPct, LengthPct)> {
    let env = Env(ctx, limits);
    parse_position_tokens(&clip_tokens(input.trim_ascii(), limits)?, &env, pool)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_positions() {
        let mut pool = StylePool::new();
        let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(
            parse_position("top right", &ctx, &limits, &mut pool),
            Some((LengthPct::Pct(100.0), LengthPct::Pct(0.0)))
        );
    }

    fn split_tokens_reference<'a>(
        input: &'a str,
        sep: Sep,
        limits: &StyleLimits,
        keep_empty: bool,
    ) -> Option<Vec<&'a str>> {
        let (mut out, mut depth, mut start) = (Vec::new(), 0usize, None);
        let max_depth = usize::from(limits.max_nesting_depth);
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
                if let Some(begin) = start.take() {
                    out.extend(input.get(begin..index));
                } else if keep_empty {
                    out.extend(Some(""));
                }
                continue;
            }
            start.get_or_insert(index);
        }
        if depth != 0 {
            return None;
        }
        if let Some(begin) = start {
            out.extend(input.get(begin..));
        } else if keep_empty {
            out.extend(Some(""));
        }
        Some(out)
    }

    fn assert_split_matches(input: &str, limits: &StyleLimits) {
        for (sep, name) in [(Sep::Comma, "comma"), (Sep::Whitespace, "ws")] {
            for keep_empty in [false, true] {
                let fast = split_tokens(input, sep, limits, keep_empty).map(|v| v.to_vec());
                let slow = split_tokens_reference(input, sep, limits, keep_empty);
                assert_eq!(fast, slow, "{name} {keep_empty} {input:?}");
            }
        }
    }

    #[test]
    fn split_tokens_swar_matches_reference() {
        let limits = StyleLimits::default();
        let cases = [
            "",
            "a",
            ",",
            "a,",
            ",a",
            "a,,b",
            "fn(a, b(c, d)) e",
            "  a\t\n\r\x0c b ",
            "a\x0bb",
            "aé,b",
            "a,(b,c),d,",
            "a)b",
            "((",
            "url(https://example.com/a,b)",
            "token_longer_than_thirty_two_bytes_0123456789_abcdefghij",
            "polygon(0 0, 100% 0, 100% 100%)",
            "f(g(h(i(1, 2), 3), 4), 5)",
        ];
        for input in cases {
            assert_split_matches(input, &limits);
        }
        fn comma(s: &str, keep: bool) -> Option<Vec<&str>> {
            split_tokens(s, Sep::Comma, &StyleLimits::default(), keep).map(|v| v.to_vec())
        }
        assert_eq!(comma("a,,b", false), Some(vec!["a", "b"]));
        assert_eq!(comma("a,,b", true), Some(vec!["a", "", "b"]));
        assert_eq!(comma("a,", true), Some(vec!["a", ""]));
        assert_eq!(comma("", true), Some(vec![""]));
        assert_eq!(comma("a)b", false), None);
        assert_eq!(
            comma("fn(a, b(c, d)) e", false),
            Some(vec!["fn(a, b(c, d)) e"])
        );
        assert_eq!(
            split_tokens("fn(a, b(c, d)) e", Sep::Whitespace, &limits, false).map(|v| v.to_vec()),
            Some(vec!["fn(a, b(c, d))", "e"])
        );
        let nested = StyleLimits {
            max_nesting_depth: 1,
            ..StyleLimits::default()
        };
        assert_eq!(split_tokens("(a(b))", Sep::Comma, &nested, false), None);
        assert_eq!(comma("(a(b))", false), Some(vec!["(a(b))"]));
        assert_eq!(
            comma(r#"f(")"),url(a\,\)),"(""#, false),
            Some(vec![r#"f(")")"#, r"url(a\,\))", r#""(""#])
        );
        assert_eq!(
            comma(r#"f("aaaaaaaaaaaaaaaaaa)", "\")"),b"#, false),
            Some(vec![r#"f("aaaaaaaaaaaaaaaaaa)", "\")")"#, "b"])
        );
        let alphabet = [
            "a", "b", ",", " ", "(", ")", "\t", "\n", "\r", "\x0b", "é", "/",
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut buf = String::new();
        for _ in 0..2000 {
            buf.clear();
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let len = (state >> 32) as usize % 24;
            for _ in 0..len {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                buf.push_str(alphabet[(state >> 32) as usize % alphabet.len()]);
            }
            assert_split_matches(&buf, &limits);
        }
    }

    #[test]
    fn split_tokens_keeps_quoted_and_escaped_separators() {
        let limits = StyleLimits::default();
        let ws =
            split_tokens(r#""a b.png" 1x"#, Sep::Whitespace, &limits, false).map(|v| v.to_vec());
        assert_eq!(ws, Some(vec![r#""a b.png""#, "1x"]));
        let comma =
            split_tokens(r#""a, b.png", red"#, Sep::Comma, &limits, false).map(|v| v.to_vec());
        assert_eq!(comma, Some(vec![r#""a, b.png""#, " red"]));
        let escaped = split_tokens(r"a\,b,c", Sep::Comma, &limits, false).map(|v| v.to_vec());
        assert_eq!(escaped, Some(vec![r"a\,b", "c"]));
    }

    #[test]
    fn url_escapes_decode_once() {
        assert_eq!(parse_url("url(\"a\\62 c\")").as_deref(), Some("abc"));
        // Unquoted escapes are accepted and decoded.
        assert_eq!(parse_url("url(a\\62 c)").as_deref(), Some("abc"));
        assert_eq!(parse_url("url(a\\ b)").as_deref(), Some("a b"));
        // An unescaped space or an unterminated string stays invalid.
        assert_eq!(parse_url("url(a b)"), None);
        assert_eq!(parse_url("url(\"a\\\")"), None);
    }

    #[test]
    fn parse_url_does_not_strip_escaped_closing_paren() {
        assert_eq!(parse_url("url(a\\)").as_deref(), Some("a)"));
        assert_eq!(parse_url("url(a\\ )").as_deref(), Some("a "));
        assert_eq!(parse_url("url(\"a\" \"b\")"), None);
        assert_eq!(parse_url("url(a)").as_deref(), Some("a"));
    }

    #[test]
    fn hundred_minus_stays_bounded_and_split_tokens_keeps_items() {
        let limits = StyleLimits::default();
        let count = 16_385;
        let over = vec!["a"; count].join(",");
        assert_eq!(
            split_tokens(&over, Sep::Comma, &limits, true).map(|v| v.len()),
            Some(count)
        );
    }

    #[test]
    fn parse_angle_deg_accepts_inverse_trig_and_rejects_spaced_units() {
        let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(parse_angle_deg("atan(1)", &ctx, &limits), Some(45.0));
        assert_eq!(parse_angle_deg("asin(0.5)", &ctx, &limits), Some(30.0));
        assert_eq!(parse_angle_deg("45deg", &ctx, &limits), Some(45.0));
        assert_eq!(parse_angle_deg("90 deg", &ctx, &limits), None);
    }
}
