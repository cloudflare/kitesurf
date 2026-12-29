// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Basic shapes, positions, clip-path, shape() and path() parsing and writing.

use std::hash::{Hash, Hasher};

use crate::inline_vec::InlineVec;
use super::serialize::{fmt_num, write_length};
use super::svg_path::{parse_path_attr, parse_svg_path, write_svg_path};
use crate::computed::types::{finite, keyword_enum, FieldOps, LengthPct};
use crate::computed::StylePool;
use crate::limits::StyleLimits;
use crate::properties::ext::value::serialize_string;
use crate::syntax::TokenKind;
use crate::values::calc::{
    calc_length_to_length_pct, eval_angle_at_depth, parse_css_number, parse_length_or_pct_at_depth,
    parse_length_or_pct_tree, strip_suffix_ci, CalcNode, EvalContext, ResolvedLengthPct,
};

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

/// Advances `i` over 8-byte chunks with no control byte, paren, quote, escape or hash.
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
            | has_byte(w, b'\\')
            | has_byte(w, b'#');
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
        if !COMMA && byte == b'#' && start.is_some() {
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
                if !COMMA && byte == b'#' {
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

/// True when the byte at `i` opens a token of its own; `,` and `/` stay with the part.
#[inline]
fn next_starts_token(bytes: &[u8], i: usize) -> bool {
    let Some(&next) = bytes.get(i) else {
        return false;
    };
    !next.is_ascii_whitespace() && !matches!(next, b',' | b'/')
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
            if depth == 0 && !COMMA && next_starts_token(bytes, i) {
                emit(input, start.take(), i, keep_empty, out);
            }
        } else if depth == 0 && is_sep::<COMMA>(byte) {
            emit(input, start.take(), i, keep_empty, out);
            i += 1;
        } else if !COMMA && depth == 0 && matches!(byte, b'"' | b'\'') {
            if let Some(begin) = start.take() {
                out.extend(input.get(begin..i));
            }
            let begin = i;
            i = skip_quoted(bytes, i);
            if next_starts_token(bytes, i) {
                out.extend(input.get(begin..i));
            } else {
                start = Some(begin);
            }
        } else if !COMMA && depth == 0 && start.is_some() && byte == b'#' {
            emit(input, start.take(), i, keep_empty, out);
            start = Some(i);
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

pub(crate) use crate::computed::types::is_zero_len;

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

keyword_enum! { FillRule { Nonzero => "nonzero", Evenodd => "evenodd" } }
keyword_enum! {
    GeometryBox {
        FillBox => "fill-box", StrokeBox => "stroke-box", ViewBox => "view-box",
        MarginBox => "margin-box", BorderBox => "border-box", PaddingBox => "padding-box",
        ContentBox => "content-box", HalfBorderBox => "half-border-box",
    }
}
keyword_enum! {
    RaySize {
        ClosestSide => "closest-side", ClosestCorner => "closest-corner",
        FarthestSide => "farthest-side", FarthestCorner => "farthest-corner", Sides => "sides",
    }
}
keyword_enum! { ControlReference { Start => "start", End => "end", Origin => "origin" } }
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShapeRadius {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
    Length(LengthPct),
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorderRadius {
    pub widths: [LengthPct; 4],
    pub heights: [LengthPct; 4],
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShapeControl {
    Absolute(LengthPct, LengthPct),
    Relative(LengthPct, LengthPct, ControlReference),
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShapeCommand {
    Move(bool, LengthPct, LengthPct),
    Line(bool, LengthPct, LengthPct),
    HLine(bool, LengthPct),
    VLine(bool, LengthPct),
    CubicCurve(bool, LengthPct, LengthPct, ShapeControl, ShapeControl),
    QuadCurve(bool, LengthPct, LengthPct, ShapeControl),
    SmoothCubic(bool, LengthPct, LengthPct, ShapeControl),
    SmoothQuad(bool, LengthPct, LengthPct),
    Arc(
        bool,
        LengthPct,
        LengthPct,
        LengthPct,
        Option<LengthPct>,
        bool,
        bool,
        f32,
    ),
    Close,
}
#[derive(Clone, Debug, PartialEq)]
pub enum ClipPathSpec {
    None,
    Inset {
        edges: [LengthPct; 4],
        round: Option<BorderRadius>,
        box_: Option<GeometryBox>,
    },
    Circle {
        radius: ShapeRadius,
        position: Option<(LengthPct, LengthPct)>,
        box_: Option<GeometryBox>,
    },
    Ellipse {
        rx: ShapeRadius,
        ry: ShapeRadius,
        position: Option<(LengthPct, LengthPct)>,
        box_: Option<GeometryBox>,
    },
    Polygon {
        fill: FillRule,
        points: Vec<(LengthPct, LengthPct)>,
        box_: Option<GeometryBox>,
    },
    Path {
        fill: FillRule,
        commands: Vec<ShapeCommand>,
        box_: Option<GeometryBox>,
    },
    Shape {
        fill: FillRule,
        commands: Vec<ShapeCommand>,
        box_: Option<GeometryBox>,
    },
    Box(GeometryBox),
    Url(String),
}
#[derive(Clone, Debug, PartialEq)]
pub struct ShapeOutsideShape {
    pub shape: ClipPathSpec,
    pub box_: GeometryBox,
}
#[derive(Clone, Debug, PartialEq)]
pub struct RayValue {
    pub angle: f32,
    pub size: RaySize,
    pub contain: bool,
    pub position: Option<(LengthPct, LengthPct)>,
}
#[derive(Clone, Debug, PartialEq)]
pub enum OffsetPathValue {
    Ray(RayValue, GeometryBox),
    Shape(ClipPathSpec, GeometryBox),
    Url(String, GeometryBox),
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
    let value = calc_length_to_length_pct(parse_length_or_pct_tree(s, env.0, env.1)?, pool, false)?;
    Some(match value {
        LengthPct::Px(px) => LengthPct::Px(clamp_nonneg(px, nonneg, reject_neg)?),
        LengthPct::Pct(pct) => LengthPct::Pct(clamp_nonneg(pct, nonneg, reject_neg)?),
        other => other,
    })
}
fn rect_shorthand(values: &[LengthPct]) -> Option<[LengthPct; 4]> {
    match values {
        [a] => Some([*a; 4]),
        [a, b] => Some([*a, *b, *a, *b]),
        [a, b, c] => Some([*a, *b, *c, *b]),
        [a, b, c, d] => Some([*a, *b, *c, *d]),
        _ => None,
    }
}
fn parse_radius_side(tokens: &[&str], env: &Env, pool: &mut StylePool) -> Option<[LengthPct; 4]> {
    let values: Vec<LengthPct> = tokens
        .iter()
        .map(|t| clip_length(t, env, pool, true))
        .collect::<Option<_>>()?;
    rect_shorthand(&values)
}
fn parse_border_radius(tokens: &[&str], env: &Env, pool: &mut StylePool) -> Option<BorderRadius> {
    let slash = tokens.iter().position(|token| *token == "/");
    let (widths, heights) = match slash {
        Some(i) => match (tokens.get(..i), tokens.get(i + 1..)) {
            (Some(widths), Some(heights)) => (widths, heights),
            _ => return None,
        },
        None => (tokens, tokens),
    };
    let widths = parse_radius_side(widths, env, pool)?;
    let heights = if slash.is_some() {
        parse_radius_side(heights, env, pool)?
    } else {
        widths
    };
    Some(BorderRadius { widths, heights })
}
fn match_keyword<T: Copy>(token: &str, words: &[(&str, T)]) -> Option<T> {
    words
        .iter()
        .find(|(name, _)| crate::ascii::eq_ci(token, name))
        .map(|(_, value)| *value)
}
pub fn parse_geometry_box(input: &str) -> Option<GeometryBox> {
    GeometryBox::parse(input.trim_ascii()).filter(|box_| *box_ != GeometryBox::HalfBorderBox)
}
pub fn geometry_box_keyword(value: GeometryBox) -> &'static str {
    value.as_str()
}
pub fn write_geometry_box(value: GeometryBox, out: &mut String) {
    out.push_str(geometry_box_keyword(value));
}
pub fn parse_shape_box(token: &str) -> Option<GeometryBox> {
    let box_ = parse_geometry_box(token)?;
    matches!(
        box_,
        GeometryBox::MarginBox
            | GeometryBox::BorderBox
            | GeometryBox::PaddingBox
            | GeometryBox::ContentBox
    )
    .then_some(box_)
}
pub fn parse_coord_box(token: &str) -> Option<GeometryBox> {
    parse_geometry_box(token).filter(|box_| *box_ != GeometryBox::MarginBox)
}
fn set_box(spec: &mut ClipPathSpec, value: Option<GeometryBox>) {
    match spec {
        ClipPathSpec::Inset { box_, .. }
        | ClipPathSpec::Circle { box_, .. }
        | ClipPathSpec::Ellipse { box_, .. }
        | ClipPathSpec::Polygon { box_, .. }
        | ClipPathSpec::Path { box_, .. }
        | ClipPathSpec::Shape { box_, .. } => *box_ = value,
        _ => {}
    }
}
fn parse_shape_and_box<T>(
    input: &str,
    limits: &StyleLimits,
    mut parse_shape: impl FnMut(&str) -> Option<T>,
    parse_box: fn(&str) -> Option<GeometryBox>,
) -> Option<(Option<T>, Option<GeometryBox>)> {
    let (mut shape, mut box_) = (None, None);
    for token in clip_tokens(input.trim_ascii(), limits)? {
        if shape.is_none() {
            if let Some(spec) = parse_shape(token) {
                shape = Some(spec);
                continue;
            }
        }
        if box_.is_none() {
            if let Some(value) = parse_box(token) {
                box_ = Some(value);
                continue;
            }
        }
        return None;
    }
    Some((shape, box_))
}
#[inline(never)]
pub fn parse_clip_path(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<ClipPathSpec> {
    let trimmed = input.trim_ascii();
    if crate::ascii::eq_ci(trimmed, "none") {
        return Some(ClipPathSpec::None);
    }
    if let Some(url) = parse_url(trimmed) {
        return Some(ClipPathSpec::Url(url));
    }
    let env = Env(ctx, limits);
    let (shape, box_) = parse_shape_and_box(
        trimmed,
        limits,
        |t| parse_basic_shape_token(t, &env, pool),
        parse_geometry_box,
    )?;
    match (shape, box_) {
        (Some(mut spec), value) => {
            set_box(&mut spec, value);
            Some(spec)
        }
        (None, Some(value)) => Some(ClipPathSpec::Box(value)),
        (None, None) => None,
    }
}
pub fn parse_basic_shape(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<ClipPathSpec> {
    let env = Env(ctx, limits);
    match clip_tokens(input.trim_ascii(), limits)?.as_slice() {
        [token] => parse_basic_shape_token(token, &env, pool),
        _ => None,
    }
}

type ShapeParser = fn(&str, &Env, &mut StylePool) -> Option<ClipPathSpec>;
const BASIC_SHAPE_PARSERS: [(&str, ShapeParser); 8] = [
    ("inset", inset),
    ("xywh", xywh),
    ("rect", rect),
    ("circle", circle),
    ("ellipse", ellipse),
    ("polygon", polygon),
    ("path", path_shape),
    ("shape", shape),
];
fn has_fill_rule_prefix(args: &str) -> bool {
    let trimmed = args.trim_ascii_start();
    FillRule::KEYWORDS.iter().any(|(word, _)| {
        trimmed
            .get(..word.len())
            .is_some_and(|head| crate::ascii::eq_ci(head, word))
            && trimmed
                .as_bytes()
                .get(word.len())
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b',')
    })
}
fn parse_basic_shape_token(token: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    parse_basic_shape_token_mode(token, env, pool, true, false)
}
#[inline(never)]
fn parse_basic_shape_token_mode(
    token: &str,
    env: &Env,
    pool: &mut StylePool,
    allow_shape: bool,
    outline: bool,
) -> Option<ClipPathSpec> {
    let (name, args) = function(token)?;
    if !allow_shape && crate::ascii::eq_ci(name, "shape") {
        return None;
    }
    let fill_rule = crate::ascii::eq_ci_any(name, &["polygon", "path", "shape"]);
    if outline && fill_rule && has_fill_rule_prefix(args) {
        return None;
    }
    BASIC_SHAPE_PARSERS
        .iter()
        .find(|(word, _)| crate::ascii::eq_ci(name, word))
        .and_then(|(_, parser)| parser(args, env, pool))
}
/// `border-shape`: one or two `<basic-shape> <geometry-box>?` groups, defaults stripped.
#[inline(never)]
pub fn parse_border_shape(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<(ClipPathSpec, Option<ClipPathSpec>)> {
    let env = Env(ctx, limits);
    let mut shapes: Vec<(ClipPathSpec, Option<GeometryBox>)> = Vec::new();
    for token in clip_tokens(input.trim_ascii(), limits)? {
        let Some(shape) = parse_basic_shape_token(token, &env, pool) else {
            let (Some(last), Some(box_)) = (shapes.last_mut(), parse_border_box(token)) else {
                return None;
            };
            if last.1.replace(box_).is_some() {
                return None;
            }
            continue;
        };
        if shapes.len() == 2 {
            return None;
        }
        shapes.push((shape, None));
    }
    let mut shapes = shapes.into_iter();
    let (mut outer, outer_box) = shapes.next()?;
    let Some((mut inner, inner_box)) = shapes.next() else {
        let box_ = outer_box.unwrap_or(GeometryBox::HalfBorderBox);
        set_box(
            &mut outer,
            (box_ != GeometryBox::HalfBorderBox).then_some(box_),
        );
        return Some((outer, None));
    };
    let outer_box = outer_box.unwrap_or(GeometryBox::BorderBox);
    let inner_box = inner_box.unwrap_or(GeometryBox::PaddingBox);
    if inner == outer && inner_box == outer_box {
        set_box(
            &mut outer,
            (outer_box != GeometryBox::HalfBorderBox).then_some(outer_box),
        );
        return Some((outer, None));
    }
    set_box(
        &mut outer,
        (outer_box != GeometryBox::BorderBox).then_some(outer_box),
    );
    set_box(
        &mut inner,
        (inner_box != GeometryBox::PaddingBox).then_some(inner_box),
    );
    Some((outer, Some(inner)))
}
fn parse_border_box(token: &str) -> Option<GeometryBox> {
    if crate::ascii::eq_ci(token, "half-border-box") {
        return Some(GeometryBox::HalfBorderBox);
    }
    parse_geometry_box(token)
}
/// `object-view-box`: only the inset-family basic shapes.
#[inline(never)]
pub fn parse_object_view_box(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<ClipPathSpec> {
    let shape = parse_basic_shape(input, ctx, limits, pool)?;
    matches!(shape, ClipPathSpec::Inset { .. }).then_some(shape)
}
#[inline(never)]
pub fn parse_shape_outside_shape(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<ShapeOutsideShape> {
    let env = Env(ctx, limits);
    let (shape, box_) = parse_shape_and_box(
        input,
        limits,
        |t| parse_basic_shape_token_mode(t, &env, pool, false, false),
        parse_shape_box,
    )?;
    Some(ShapeOutsideShape {
        shape: shape?,
        box_: box_.unwrap_or(GeometryBox::MarginBox),
    })
}
pub fn parse_d_path(input: &str) -> Option<Vec<ShapeCommand>> {
    parse_svg_path(input)
}
enum OffsetPathFunction {
    Ray(RayValue),
    Shape(ClipPathSpec),
    Url(String),
}
fn parse_ray_size(token: &str) -> Option<RaySize> {
    RaySize::parse(token)
}
/// ray() takes an <angle>, so the unitless zero that older angle syntax allows is invalid.
fn parse_ray_angle(token: &str, env: &Env) -> Option<f32> {
    if crate::ascii::parse_css_f32(token).is_some() {
        return None;
    }
    parse_angle_deg(token, env.0, env.1)
}
#[inline(never)]
fn parse_ray(args: &str, env: &Env, pool: &mut StylePool) -> Option<RayValue> {
    let tokens = clip_tokens(args, env.1)?;
    let (mut angle, mut size, mut contain, mut position, mut idx) =
        (None, None, false, None, 0usize);
    while idx < tokens.len() {
        let start = idx;
        if angle.is_none() {
            if let Some(value) = tokens.get(idx).and_then(|t| parse_ray_angle(t, env)) {
                angle = Some(value);
                idx += 1;
            }
        }
        if size.is_none() && idx < tokens.len() {
            if let Some(value) = tokens.get(idx).and_then(|t| parse_ray_size(t)) {
                size = Some(value);
                idx += 1;
                continue;
            }
        }
        if !contain
            && idx < tokens.len()
            && tokens
                .get(idx)
                .is_some_and(|t| crate::ascii::eq_ci(t, "contain"))
        {
            contain = true;
            idx += 1;
            continue;
        }
        if position.is_none()
            && idx < tokens.len()
            && tokens
                .get(idx)
                .is_some_and(|t| crate::ascii::eq_ci(t, "at"))
        {
            let (x, y, used) = parse_position_used(tokens.get(idx + 1..)?, env, pool)?;
            position = Some((x, y));
            idx += 1 + used;
            continue;
        }
        if idx == start {
            return None;
        }
    }
    Some(RayValue {
        angle: angle?,
        size: size.unwrap_or(RaySize::ClosestSide),
        contain,
        position,
    })
}
#[inline(never)]
fn parse_offset_path_function(
    token: &str,
    env: &Env,
    pool: &mut StylePool,
) -> Option<OffsetPathFunction> {
    if let Some((name, args)) = function(token) {
        if crate::ascii::eq_ci(name, "ray") {
            return Some(OffsetPathFunction::Ray(parse_ray(args, env, pool)?));
        }
    }
    if let Some(url) = parse_url(token) {
        return Some(OffsetPathFunction::Url(url));
    }
    parse_basic_shape_token_mode(token, env, pool, true, true).map(OffsetPathFunction::Shape)
}
#[inline(never)]
pub fn parse_offset_path_value(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<OffsetPathValue> {
    let env = Env(ctx, limits);
    let (path, box_) = parse_shape_and_box(
        input,
        limits,
        |t| parse_offset_path_function(t, &env, pool),
        parse_coord_box,
    )?;
    let box_ = box_.unwrap_or(GeometryBox::BorderBox);
    Some(match path? {
        OffsetPathFunction::Ray(ray) => OffsetPathValue::Ray(ray, box_),
        OffsetPathFunction::Shape(shape) => OffsetPathValue::Shape(shape, box_),
        OffsetPathFunction::Url(url) => OffsetPathValue::Url(url, box_),
    })
}
fn split_round<'a, 'b>(tokens: &'a [&'b str]) -> (&'a [&'b str], Option<&'a [&'b str]>) {
    match tokens.iter().position(|t| crate::ascii::eq_ci(t, "round")) {
        Some(i) => match (tokens.get(..i), tokens.get(i + 1..)) {
            (Some(head), Some(tail)) => (head, Some(tail)),
            _ => (tokens, None),
        },
        None => (tokens, None),
    }
}
type EdgeParser = fn(&[&str], &Env, &mut StylePool) -> Option<[LengthPct; 4]>;
#[inline(never)]
fn inset_like(
    args: &str,
    env: &Env,
    pool: &mut StylePool,
    parse: EdgeParser,
) -> Option<ClipPathSpec> {
    let tokens = clip_tokens(args, env.1)?;
    let (head, tail) = split_round(&tokens);
    let edges = parse(head, env, pool)?;
    let round = match tail {
        Some(tokens) => Some(parse_border_radius(tokens, env, pool)?),
        None => None,
    };
    Some(ClipPathSpec::Inset {
        edges,
        round,
        box_: None,
    })
}
fn inset_edges(head: &[&str], env: &Env, pool: &mut StylePool) -> Option<[LengthPct; 4]> {
    let values: Vec<LengthPct> = head
        .iter()
        .map(|t| clip_length(t, env, pool, false))
        .collect::<Option<_>>()?;
    rect_shorthand(&values)
}
fn xywh_edges(head: &[&str], env: &Env, pool: &mut StylePool) -> Option<[LengthPct; 4]> {
    let (x_tok, y_tok, width_tok, height_tok) = match head {
        [x, y, w, h] => (x, y, w, h),
        _ => return None,
    };
    let (x, y) = (
        clip_length(x_tok, env, pool, false)?,
        clip_length(y_tok, env, pool, false)?,
    );
    let width = clip_length(width_tok, env, pool, true)?;
    let height = clip_length(height_tok, env, pool, true)?;
    Some([
        y,
        hundred_minus(&[x, width], pool),
        hundred_minus(&[y, height], pool),
        x,
    ])
}
fn rect_edges(head: &[&str], env: &Env, pool: &mut StylePool) -> Option<[LengthPct; 4]> {
    if head.len() != 4 {
        return None;
    }
    let mut edges = [LengthPct::Px(0.0); 4];
    for (index, (slot, token)) in edges.iter_mut().zip(head).enumerate() {
        *slot = if crate::ascii::eq_ci(token, "auto") {
            LengthPct::Pct(0.0)
        } else {
            let value = clip_length(token, env, pool, false)?;
            if matches!(index, 0 | 3) {
                value
            } else {
                hundred_minus(&[value], pool)
            }
        };
    }
    Some(edges)
}
#[inline(never)]
fn inset(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    inset_like(args, env, pool, inset_edges)
}
#[inline(never)]
fn xywh(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    inset_like(args, env, pool, xywh_edges)
}
#[inline(never)]
fn rect(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    inset_like(args, env, pool, rect_edges)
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
    if has_offset(x) != has_offset(y) {
        return None;
    }
    Some((pos_computed(x, pool), pos_computed(y, pool), idx))
}
fn has_offset(comp: PosComp) -> bool {
    matches!(comp, PosComp::Side(_, Some(_)))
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
fn parse_at_position(
    tokens: &[&str],
    env: &Env,
    pool: &mut StylePool,
) -> Option<Option<(LengthPct, LengthPct)>> {
    if tokens.is_empty() {
        return Some(None);
    }
    let first = *tokens.first()?;
    if !crate::ascii::eq_ci(first, "at") {
        return None;
    }
    Some(Some(parse_position_tokens(tokens.get(1..)?, env, pool)?))
}
const SHAPE_RADIUS_KEYWORDS: [(&str, ShapeRadius); 4] = [
    ("closest-side", ShapeRadius::ClosestSide),
    ("farthest-side", ShapeRadius::FarthestSide),
    ("closest-corner", ShapeRadius::ClosestCorner),
    ("farthest-corner", ShapeRadius::FarthestCorner),
];
fn try_shape_radius(
    tokens: &[&str],
    env: &Env,
    pool: &mut StylePool,
) -> Option<(ShapeRadius, usize)> {
    let token = *tokens.first()?;
    if let Some(value) = match_keyword(token, &SHAPE_RADIUS_KEYWORDS) {
        return Some((value, 1));
    }
    Some((ShapeRadius::Length(clip_length(token, env, pool, true)?), 1))
}
#[inline(never)]
fn circle(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    let tokens = clip_tokens(args, env.1)?;
    let (radius, idx) =
        try_shape_radius(&tokens, env, pool).unwrap_or((ShapeRadius::ClosestSide, 0));
    let position = parse_at_position(tokens.get(idx..)?, env, pool)?;
    Some(ClipPathSpec::Circle {
        radius,
        position,
        box_: None,
    })
}
#[inline(never)]
fn ellipse(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    let tokens = clip_tokens(args, env.1)?;
    let (mut rx, mut ry, mut idx) = (ShapeRadius::ClosestSide, ShapeRadius::ClosestSide, 0);
    if let Some((first, used_first)) = try_shape_radius(&tokens, env, pool) {
        if let Some((second, used_second)) = try_shape_radius(tokens.get(used_first..)?, env, pool)
        {
            if matches!(
                first,
                ShapeRadius::ClosestCorner | ShapeRadius::FarthestCorner
            ) || matches!(
                second,
                ShapeRadius::ClosestCorner | ShapeRadius::FarthestCorner
            ) {
                return None;
            }
            rx = first;
            ry = second;
            idx = used_first + used_second;
        }
    }
    let position = parse_at_position(tokens.get(idx..)?, env, pool)?;
    Some(ClipPathSpec::Ellipse {
        rx,
        ry,
        position,
        box_: None,
    })
}
fn fill_rule_word(token: &str) -> Option<FillRule> {
    FillRule::parse(token)
}
#[inline(never)]
fn polygon(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    let parts = split_tokens(args, Sep::Comma, env.1, true)?;
    let (fill, skip) = match fill_rule_word(parts.first()?.trim_ascii()) {
        Some(fill) => (fill, 1),
        None => (FillRule::Nonzero, 0),
    };
    let mut points = Vec::new();
    for part in parts.get(skip..)? {
        let tokens = clip_tokens(part, env.1)?;
        let [x_tok, y_tok] = tokens.as_slice() else {
            return None;
        };
        let point = (
            clip_length(x_tok, env, pool, false)?,
            clip_length(y_tok, env, pool, false)?,
        );
        points.push(point);
    }
    (!points.is_empty()).then_some(ClipPathSpec::Polygon {
        fill,
        points,
        box_: None,
    })
}
fn parse_fill_comma(s: &str) -> (FillRule, &str) {
    let Some((head, rest)) = s.split_once(',') else {
        return (FillRule::Nonzero, s);
    };
    match fill_rule_word(head.trim_end()) {
        Some(fill) => (fill, rest),
        None => (FillRule::Nonzero, s),
    }
}
#[inline(never)]
fn path_shape(args: &str, _env: &Env, _pool: &mut StylePool) -> Option<ClipPathSpec> {
    let (fill, rest) = parse_fill_comma(args.trim_ascii());
    let rest = rest.trim_ascii();
    let quote = *rest.as_bytes().first()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let inner = rest.get(1..)?.strip_suffix(quote as char)?;
    let commands = parse_svg_path(inner)?;
    (!commands.is_empty()).then_some(ClipPathSpec::Path {
        fill,
        commands,
        box_: None,
    })
}
fn abs_by(tokens: &[&str], idx: &mut usize) -> Option<bool> {
    let token = *tokens.get(*idx)?;
    *idx += 1;
    if crate::ascii::eq_ci(token, "to") {
        Some(true)
    } else if crate::ascii::eq_ci(token, "by") {
        Some(false)
    } else {
        None
    }
}
fn parse_shape_point(
    tokens: &[&str],
    idx: &mut usize,
    env: &Env,
    pool: &mut StylePool,
) -> Option<(bool, LengthPct, LengthPct)> {
    let abs = abs_by(tokens, idx)?;
    if abs {
        let (x, y, used) = parse_position_used(tokens.get(*idx..)?, env, pool)?;
        *idx += used;
        return Some((true, x, y));
    }
    let x = clip_length(tokens.get(*idx)?, env, pool, false)?;
    *idx += 1;
    let y = clip_length(tokens.get(*idx)?, env, pool, false)?;
    *idx += 1;
    Some((false, x, y))
}
const AXIS_KEYWORDS: [[(&str, f32); 5]; 2] = [
    [
        ("left", 0.0),
        ("x-start", 0.0),
        ("center", 50.0),
        ("right", 100.0),
        ("x-end", 100.0),
    ],
    [
        ("top", 0.0),
        ("y-start", 0.0),
        ("center", 50.0),
        ("bottom", 100.0),
        ("y-end", 100.0),
    ],
];
fn axis_keyword(token: &str, horizontal: bool) -> Option<LengthPct> {
    match_keyword(token, AXIS_KEYWORDS.get(usize::from(!horizontal))?).map(LengthPct::Pct)
}
fn parse_axis_endpoint(
    tokens: &[&str],
    idx: &mut usize,
    horizontal: bool,
    env: &Env,
    pool: &mut StylePool,
) -> Option<(bool, LengthPct)> {
    let abs = abs_by(tokens, idx)?;
    let token = *tokens.get(*idx)?;
    *idx += 1;
    if !abs {
        return Some((false, clip_length(token, env, pool, false)?));
    }
    Some((
        true,
        axis_keyword(token, horizontal).or_else(|| clip_length(token, env, pool, false))?,
    ))
}
fn parse_control_reference(token: &str) -> Option<ControlReference> {
    ControlReference::parse(token)
}
#[inline(never)]
fn parse_shape_control(
    tokens: &[&str],
    idx: &mut usize,
    is_abs: bool,
    env: &Env,
    pool: &mut StylePool,
) -> Option<ShapeControl> {
    let save = *idx;
    if let (Some(first), Some(second)) = (tokens.get(*idx), tokens.get(*idx + 1)) {
        if let (Some(x), Some(y)) = (
            clip_length(first, env, pool, false),
            clip_length(second, env, pool, false),
        ) {
            *idx += 2;
            let mut reference = if is_abs {
                ControlReference::Origin
            } else {
                ControlReference::Start
            };
            if tokens
                .get(*idx)
                .is_some_and(|t| crate::ascii::eq_ci(t, "from"))
            {
                *idx += 1;
                reference = parse_control_reference(tokens.get(*idx)?)?;
                *idx += 1;
            }
            return Some(ShapeControl::Relative(x, y, reference));
        }
    }
    *idx = save;
    if !is_abs {
        return None;
    }
    let (x, y, used) = parse_position_used(tokens.get(*idx..)?, env, pool)?;
    *idx += used;
    Some(ShapeControl::Absolute(x, y))
}
#[inline(never)]
fn parse_arc_flags(tokens: &[&str], idx: &mut usize, env: &Env) -> Option<(bool, bool, f32)> {
    let (mut cw, mut large, mut rotate, mut has_cw, mut has_large, mut has_rotate) =
        (false, false, 0.0, false, false, false);
    while let Some(token) = tokens.get(*idx).copied() {
        if !has_cw && (crate::ascii::eq_ci(token, "cw") || crate::ascii::eq_ci(token, "ccw")) {
            cw = crate::ascii::eq_ci(token, "cw");
            has_cw = true;
            *idx += 1;
        } else if !has_large
            && (crate::ascii::eq_ci(token, "large") || crate::ascii::eq_ci(token, "small"))
        {
            large = crate::ascii::eq_ci(token, "large");
            has_large = true;
            *idx += 1;
        } else if !has_rotate && crate::ascii::eq_ci(token, "rotate") {
            *idx += 1;
            rotate = parse_angle_deg(tokens.get(*idx)?, env.0, env.1)?;
            has_rotate = true;
            *idx += 1;
        } else {
            break;
        }
    }
    Some((cw, large, rotate))
}
#[inline(never)]
fn parse_curve(
    tokens: &[&str],
    idx: &mut usize,
    env: &Env,
    pool: &mut StylePool,
) -> Option<ShapeCommand> {
    let (abs, x, y) = parse_shape_point(tokens, idx, env, pool)?;
    if !tokens
        .get(*idx)
        .is_some_and(|t| crate::ascii::eq_ci(t, "with"))
    {
        return None;
    }
    *idx += 1;
    let control1 = parse_shape_control(tokens, idx, abs, env, pool)?;
    if tokens.get(*idx).is_some_and(|t| *t == "/") {
        *idx += 1;
        Some(ShapeCommand::CubicCurve(
            abs,
            x,
            y,
            control1,
            parse_shape_control(tokens, idx, abs, env, pool)?,
        ))
    } else {
        Some(ShapeCommand::QuadCurve(abs, x, y, control1))
    }
}
#[inline(never)]
fn parse_smooth(
    tokens: &[&str],
    idx: &mut usize,
    env: &Env,
    pool: &mut StylePool,
) -> Option<ShapeCommand> {
    let (abs, x, y) = parse_shape_point(tokens, idx, env, pool)?;
    if tokens
        .get(*idx)
        .is_some_and(|t| crate::ascii::eq_ci(t, "with"))
    {
        *idx += 1;
        Some(ShapeCommand::SmoothCubic(
            abs,
            x,
            y,
            parse_shape_control(tokens, idx, abs, env, pool)?,
        ))
    } else {
        Some(ShapeCommand::SmoothQuad(abs, x, y))
    }
}
#[inline(never)]
fn parse_arc(
    tokens: &[&str],
    idx: &mut usize,
    env: &Env,
    pool: &mut StylePool,
) -> Option<ShapeCommand> {
    let (abs, x, y) = parse_shape_point(tokens, idx, env, pool)?;
    if !tokens
        .get(*idx)
        .is_some_and(|t| crate::ascii::eq_ci(t, "of"))
    {
        return None;
    }
    *idx += 1;
    let rx = clip_length(tokens.get(*idx)?, env, pool, false)?;
    *idx += 1;
    let ry = tokens.get(*idx).and_then(|t| {
        clip_length(t, env, pool, false).inspect(|_| {
            *idx += 1;
        })
    });
    let (cw, large, rotate) = parse_arc_flags(tokens, idx, env)?;
    Some(ShapeCommand::Arc(abs, x, y, rx, ry, cw, large, rotate))
}
#[derive(Clone, Copy, PartialEq)]
enum ShapeCmdKind {
    Close,
    Move,
    Line,
    HLine,
    VLine,
    Curve,
    Smooth,
    Arc,
}
const SHAPE_COMMAND_NAMES: [(&str, ShapeCmdKind); 8] = [
    ("close", ShapeCmdKind::Close),
    ("move", ShapeCmdKind::Move),
    ("line", ShapeCmdKind::Line),
    ("hline", ShapeCmdKind::HLine),
    ("vline", ShapeCmdKind::VLine),
    ("curve", ShapeCmdKind::Curve),
    ("smooth", ShapeCmdKind::Smooth),
    ("arc", ShapeCmdKind::Arc),
];
#[inline(never)]
fn parse_shape_command(part: &str, env: &Env, pool: &mut StylePool) -> Option<ShapeCommand> {
    let tokens = clip_tokens(part, env.1)?;
    let keyword = *tokens.first()?;
    let kind = match_keyword(keyword, &SHAPE_COMMAND_NAMES)?;
    if kind == ShapeCmdKind::Close {
        return (tokens.len() == 1).then_some(ShapeCommand::Close);
    }
    let mut idx = 1;
    let command = match kind {
        ShapeCmdKind::Move | ShapeCmdKind::Line => {
            let (abs, x, y) = parse_shape_point(&tokens, &mut idx, env, pool)?;
            if kind == ShapeCmdKind::Move {
                ShapeCommand::Move(abs, x, y)
            } else {
                ShapeCommand::Line(abs, x, y)
            }
        }
        ShapeCmdKind::HLine | ShapeCmdKind::VLine => {
            let horizontal = kind == ShapeCmdKind::HLine;
            let (abs, value) = parse_axis_endpoint(&tokens, &mut idx, horizontal, env, pool)?;
            if horizontal {
                ShapeCommand::HLine(abs, value)
            } else {
                ShapeCommand::VLine(abs, value)
            }
        }
        ShapeCmdKind::Curve => parse_curve(&tokens, &mut idx, env, pool)?,
        ShapeCmdKind::Smooth => parse_smooth(&tokens, &mut idx, env, pool)?,
        ShapeCmdKind::Arc => parse_arc(&tokens, &mut idx, env, pool)?,
        ShapeCmdKind::Close => return None,
    };
    (idx == tokens.len()).then_some(command)
}
#[inline(never)]
fn shape(args: &str, env: &Env, pool: &mut StylePool) -> Option<ClipPathSpec> {
    let parts = split_tokens(args, Sep::Comma, env.1, false)?;
    if parts.len() < 2 {
        return None;
    }
    let tokens = clip_tokens(parts.first()?, env.1)?;
    let (fill, mut idx) = match fill_rule_word(tokens.first()?) {
        Some(fill) => (fill, 1),
        None => (FillRule::Nonzero, 0),
    };
    if !tokens
        .get(idx)
        .is_some_and(|t| crate::ascii::eq_ci(t, "from"))
    {
        return None;
    }
    idx += 1;
    let (x, y, used) = parse_position_used(tokens.get(idx..)?, env, pool)?;
    if idx + used != tokens.len() {
        return None;
    }
    let mut commands = Vec::new();
    commands.push(ShapeCommand::Move(true, x, y));
    for part in parts.get(1..)? {
        commands.push(parse_shape_command(part, env, pool)?);
    }
    Some(ClipPathSpec::Shape {
        fill,
        commands,
        box_: None,
    })
}

fn write_rect_shorthand(values: &[LengthPct; 4], pool: &StylePool, out: &mut String) {
    let [a, b, c, d] = *values;
    write_length(pool, a, out);
    let (same_vertical, same_horizontal) = (a == c, b == d);
    if same_vertical && same_horizontal && a == b {
        return;
    }
    out.push(' ');
    write_length(pool, b, out);
    if same_vertical && same_horizontal {
        return;
    }
    out.push(' ');
    write_length(pool, c, out);
    if same_horizontal {
        return;
    }
    out.push(' ');
    write_length(pool, d, out);
}
fn write_border_radius(radius: BorderRadius, pool: &StylePool, out: &mut String) {
    let (wz, hz) = (
        radius.widths.iter().all(|v| is_zero_len(*v)),
        radius.heights.iter().all(|v| is_zero_len(*v)),
    );
    if wz && hz {
        return;
    }
    out.push_str(" round ");
    write_rect_shorthand(&radius.widths, pool, out);
    if radius.widths != radius.heights {
        out.push_str(" / ");
        write_rect_shorthand(&radius.heights, pool, out);
    }
}
fn write_radius(radius: ShapeRadius, pool: &StylePool, out: &mut String) {
    match radius {
        ShapeRadius::Length(value) => write_length(pool, value, out),
        _ => out.push_str(
            SHAPE_RADIUS_KEYWORDS
                .iter()
                .find(|(_, v)| *v == radius)
                .map_or("", |(name, _)| *name),
        ),
    }
}
pub fn write_position(pool: &StylePool, position: (LengthPct, LengthPct), out: &mut String) {
    write_length(pool, position.0, out);
    out.push(' ');
    write_length(pool, position.1, out);
}
fn write_at_position(
    position: Option<(LengthPct, LengthPct)>,
    spaced: bool,
    pool: &StylePool,
    out: &mut String,
) {
    let Some(position) = position else {
        return;
    };
    if spaced {
        out.push(' ');
    }
    out.push_str("at ");
    write_position(pool, position, out);
}
fn write_point(abs: bool, x: LengthPct, y: LengthPct, pool: &StylePool, out: &mut String) {
    out.push_str(if abs { "to " } else { "by " });
    write_position(pool, (x, y), out);
}
fn write_control(control: ShapeControl, endpoint_abs: bool, pool: &StylePool, out: &mut String) {
    match control {
        ShapeControl::Absolute(x, y) => write_position(pool, (x, y), out),
        ShapeControl::Relative(x, y, reference) => {
            write_position(pool, (x, y), out);
            let default = if endpoint_abs {
                ControlReference::Origin
            } else {
                ControlReference::Start
            };
            if reference != default {
                out.push_str(match reference {
                    ControlReference::Start => " from start",
                    ControlReference::End => " from end",
                    ControlReference::Origin => " from origin",
                });
            }
        }
    }
}
fn write_axis_command(out: &mut String, word: &str, abs: bool, value: LengthPct, pool: &StylePool) {
    out.push_str(word);
    out.push_str(if abs { "to " } else { "by " });
    write_length(pool, value, out);
}
fn write_xy_command(
    out: &mut String,
    word: &str,
    abs: bool,
    x: LengthPct,
    y: LengthPct,
    pool: &StylePool,
) {
    out.push_str(word);
    write_point(abs, x, y, pool, out);
}
#[inline(never)]
fn write_shape_command(command: &ShapeCommand, pool: &StylePool, out: &mut String) {
    match *command {
        ShapeCommand::Move(abs, x, y) => write_xy_command(out, "move ", abs, x, y, pool),
        ShapeCommand::Line(abs, x, y) => write_xy_command(out, "line ", abs, x, y, pool),
        ShapeCommand::HLine(abs, x) => write_axis_command(out, "hline ", abs, x, pool),
        ShapeCommand::VLine(abs, y) => write_axis_command(out, "vline ", abs, y, pool),
        ShapeCommand::CubicCurve(abs, x, y, c1, c2) => {
            out.push_str("curve ");
            write_point(abs, x, y, pool, out);
            out.push_str(" with ");
            write_control(c1, abs, pool, out);
            out.push_str(" / ");
            write_control(c2, abs, pool, out);
        }
        ShapeCommand::QuadCurve(abs, x, y, c1) => {
            out.push_str("curve ");
            write_point(abs, x, y, pool, out);
            out.push_str(" with ");
            write_control(c1, abs, pool, out);
        }
        ShapeCommand::SmoothCubic(abs, x, y, c2) => {
            out.push_str("smooth ");
            write_point(abs, x, y, pool, out);
            out.push_str(" with ");
            write_control(c2, abs, pool, out);
        }
        ShapeCommand::SmoothQuad(abs, x, y) => {
            out.push_str("smooth ");
            write_point(abs, x, y, pool, out);
        }
        ShapeCommand::Arc(abs, x, y, rx, ry, cw, large, rotate) => {
            out.push_str("arc ");
            write_point(abs, x, y, pool, out);
            out.push_str(" of ");
            write_length(pool, rx, out);
            if let Some(ry) = ry {
                out.push(' ');
                write_length(pool, ry, out);
            }
            if cw {
                out.push_str(" cw");
            }
            if large {
                out.push_str(" large");
            }
            if rotate != 0.0 {
                out.push_str(&format!(" rotate {}deg", fmt_num(rotate)));
            }
        }
        ShapeCommand::Close => out.push_str("close"),
    }
}
fn write_fill_rule(fill: FillRule, separator: &str, out: &mut String) {
    if fill == FillRule::Evenodd {
        out.push_str("evenodd");
        out.push_str(separator);
    }
}
#[inline(never)]
pub fn write_basic_shape(pool: &StylePool, spec: &ClipPathSpec, out: &mut String) -> bool {
    match spec {
        ClipPathSpec::Inset { edges, round, .. } => {
            out.push_str("inset(");
            write_rect_shorthand(edges, pool, out);
            if let Some(radius) = round {
                write_border_radius(*radius, pool, out);
            }
            out.push(')');
        }
        ClipPathSpec::Circle {
            radius, position, ..
        } => {
            out.push_str("circle(");
            let has_radius = *radius != ShapeRadius::ClosestSide;
            if has_radius {
                write_radius(*radius, pool, out);
            }
            write_at_position(*position, has_radius, pool, out);
            out.push(')');
        }
        ClipPathSpec::Ellipse {
            rx, ry, position, ..
        } => {
            out.push_str("ellipse(");
            let has_radii = *rx != ShapeRadius::ClosestSide || *ry != ShapeRadius::ClosestSide;
            if has_radii {
                write_radius(*rx, pool, out);
                out.push(' ');
                write_radius(*ry, pool, out);
            }
            write_at_position(*position, has_radii, pool, out);
            out.push(')');
        }
        ClipPathSpec::Polygon { fill, points, .. } => {
            out.push_str("polygon(");
            write_fill_rule(*fill, ", ", out);
            for (index, (x, y)) in points.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_position(pool, (*x, *y), out);
            }
            out.push(')');
        }
        ClipPathSpec::Path { fill, commands, .. } => {
            out.push_str("path(");
            write_fill_rule(*fill, ", ", out);
            out.push('"');
            write_svg_path(commands, out);
            out.push_str("\")");
        }
        ClipPathSpec::Shape { fill, commands, .. } => {
            out.push_str("shape(");
            write_fill_rule(*fill, " ", out);
            out.push_str("from ");
            if let Some(ShapeCommand::Move(_, x, y)) = commands.first() {
                write_position(pool, (*x, *y), out);
            }
            if commands.len() > 1 {
                out.push_str(", ");
                for (index, command) in commands.iter().skip(1).enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    write_shape_command(command, pool, out);
                }
            }
            out.push(')');
        }
        _ => return false,
    }
    true
}
/// A basic shape with its optional geometry box, for border-shape and object-view-box.
pub fn write_shape_value(pool: &StylePool, spec: &ClipPathSpec, out: &mut String) {
    write_basic_shape(pool, spec, out);
    if let Some(box_) = shape_box(spec) {
        out.push(' ');
        write_geometry_box(box_, out);
    }
}
pub fn write_shape_outside(pool: &StylePool, value: &ShapeOutsideShape, out: &mut String) {
    write_basic_shape(pool, &value.shape, out);
    if value.box_ != GeometryBox::MarginBox {
        out.push(' ');
        write_geometry_box(value.box_, out);
    }
}
fn ray_size_keyword(size: RaySize) -> &'static str {
    size.as_str()
}
fn write_url(url: &str, out: &mut String) {
    out.push_str("url(");
    serialize_string(url, out);
    out.push(')');
}
fn write_ray(value: &RayValue, pool: &StylePool, out: &mut String) {
    out.push_str("ray(");
    out.push_str(&fmt_num(value.angle));
    out.push_str("deg");
    if value.size != RaySize::ClosestSide {
        out.push(' ');
        out.push_str(ray_size_keyword(value.size));
    }
    if value.contain {
        out.push_str(" contain");
    }
    if let Some(position) = value.position {
        out.push_str(" at ");
        write_position(pool, position, out);
    }
    out.push(')');
}
pub fn write_offset_path(pool: &StylePool, value: &OffsetPathValue, out: &mut String) {
    let box_ = match value {
        OffsetPathValue::Ray(_, b) | OffsetPathValue::Shape(_, b) | OffsetPathValue::Url(_, b) => {
            *b
        }
    };
    match value {
        OffsetPathValue::Ray(ray, _) => write_ray(ray, pool, out),
        OffsetPathValue::Shape(shape, _) => {
            write_basic_shape(pool, shape, out);
        }
        OffsetPathValue::Url(url, _) => write_url(url, out),
    }
    if box_ != GeometryBox::BorderBox {
        out.push(' ');
        write_geometry_box(box_, out);
    }
}
pub fn write_d_path(commands: &[ShapeCommand], out: &mut String) {
    out.push_str("path(\"");
    write_svg_path(commands, out);
    out.push_str("\")");
}
/// Writes the computed `d` of a path attribute.
pub fn write_path_attr(text: &str, out: &mut String) {
    let commands = parse_path_attr(text);
    if commands.is_empty() {
        out.push_str("none");
    } else {
        write_d_path(&commands, out);
    }
}
pub fn hash_shape_commands<H: Hasher>(commands: &[ShapeCommand], state: &mut H) {
    commands.len().hash(state);
    for command in commands {
        command.hash_field(state);
    }
}
pub fn hash_shape_outside<H: Hasher>(value: &ShapeOutsideShape, state: &mut H) {
    value.shape.hash_field(state);
    value.box_.hash_field(state);
}
pub fn hash_offset_path<H: Hasher>(value: &OffsetPathValue, state: &mut H) {
    match value {
        OffsetPathValue::Ray(ray, box_) => {
            0u8.hash(state);
            ray.angle.hash_field(state);
            ray.size.hash_field(state);
            box_.hash_field(state);
        }
        OffsetPathValue::Shape(shape, box_) => {
            1u8.hash(state);
            shape.hash_field(state);
            box_.hash_field(state);
        }
        OffsetPathValue::Url(url, box_) => {
            2u8.hash(state);
            url.hash(state);
            box_.hash_field(state);
        }
    }
}
fn shape_box(spec: &ClipPathSpec) -> Option<GeometryBox> {
    match spec {
        ClipPathSpec::Inset { box_, .. }
        | ClipPathSpec::Circle { box_, .. }
        | ClipPathSpec::Ellipse { box_, .. }
        | ClipPathSpec::Polygon { box_, .. }
        | ClipPathSpec::Path { box_, .. }
        | ClipPathSpec::Shape { box_, .. } => *box_,
        _ => None,
    }
}
#[inline(never)]
pub fn write_clip_path(pool: &StylePool, spec: Option<&ClipPathSpec>) -> String {
    let Some(spec) = spec else {
        return "none".to_owned();
    };
    let mut out = String::new();
    match spec {
        ClipPathSpec::None => return "none".to_owned(),
        ClipPathSpec::Url(url) => write_url(url, &mut out),
        ClipPathSpec::Box(box_) => write_geometry_box(*box_, &mut out),
        _ => {
            write_basic_shape(pool, spec, &mut out);
            if let Some(box_) = shape_box(spec) {
                if box_ != GeometryBox::BorderBox {
                    out.push(' ');
                    write_geometry_box(box_, &mut out);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_commands_print_absolute() {
        let mut out = String::new();
        let commands = parse_d_path("m 9 18 l 6 -6 c 1 2 3 4 5 6 z").expect("valid");
        write_d_path(&commands, &mut out);
        assert_eq!(out, "path(\"M 9 18 L 15 12 C 16 14 18 16 20 18 Z\")");
        let mut out = String::new();
        let commands = parse_d_path("m5 5v3h2l1 1zl1 1m1 1h1").expect("valid");
        write_d_path(&commands, &mut out);
        let expected = "path(\"M 5 5 V 8 H 7 L 8 9 Z L 6 6 M 7 7 H 8\")";
        assert_eq!(out, expected);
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
    fn path_hash_covers_command_values() {
        let hash = |path: &str| {
            let commands = parse_d_path(path).expect("valid path");
            let mut state = crate::hash::KeyedHasher::default();
            hash_shape_commands(&commands, &mut state);
            state.finish()
        };
        assert_ne!(hash("M1 2L3 4"), hash("M1 2L3 5"));
        assert_eq!(hash("M1 2L3 4"), hash("M1 2l2 2"));
        assert_ne!(hash("M1 2L3 4"), hash("M1 2l3 4"));
        assert_eq!(hash("M0 2L3 4"), hash("M-0 2L3 4"));
    }

    fn ws_split(input: &str) -> Option<Vec<&str>> {
        let limits = StyleLimits::default();
        let parts = split_tokens(input, Sep::Whitespace, &limits, false)?;
        Some(parts.as_slice().to_vec())
    }

    #[test]
    fn splits_adjacent_tokens_without_whitespace() {
        let cases: [(&str, &[&str]); 12] = [
            ("blur(5px)contrast(1.5)", &["blur(5px)", "contrast(1.5)"]),
            ("grayscale()invert()", &["grayscale()", "invert()"]),
            ("1px solid#000", &["1px", "solid", "#000"]),
            ("0 2px 4px#000", &["0", "2px", "4px", "#000"]),
            ("#fff", &["#fff"]),
            ("url(a.png)no-repeat", &["url(a.png)", "no-repeat"]),
            (
                "12px/1.5\"Helvetica Neue\",sans-serif",
                &["12px/1.5", "\"Helvetica Neue\",sans-serif"],
            ),
            ("1px-2px", &["1px-2px"]),
            ("10px-webkit-x", &["10px-webkit-x"]),
            ("url(a#b)", &["url(a#b)"]),
            ("\\#x", &["\\#x"]),
            ("U+26-ff", &["U+26-ff"]),
        ];
        for (input, want) in cases {
            assert_eq!(ws_split(input).as_deref(), Some(want), "{input}");
        }
    }

    #[test]
    fn parses_clip_path_shapes() {
        assert_eq!(clip("none"), Some(ClipPathSpec::None));
        let inset = clip("inset(10px 20% 30px 40% round 5px)").unwrap();
        assert!(matches!(
            inset,
            ClipPathSpec::Inset { edges, round: Some(BorderRadius { widths, heights }), box_: None }
                if edges[0] == LengthPct::Px(10.0) && edges[1] == LengthPct::Pct(20.0)
                    && edges[2] == LengthPct::Px(30.0) && edges[3] == LengthPct::Pct(40.0)
                    && widths == [LengthPct::Px(5.0); 4] && heights == widths
        ));
        assert!(matches!(
            clip("circle(50%)"),
            Some(ClipPathSpec::Circle {
                radius: ShapeRadius::Length(LengthPct::Pct(50.0)),
                position: None,
                box_: None
            })
        ));
        let polygon = clip("polygon(0 0, 100% 0, 100% 100%)").unwrap();
        assert!(
            matches!(polygon, ClipPathSpec::Polygon { fill: FillRule::Nonzero, points, box_: None } if points.len() == 3)
        );
        assert!(matches!(
            clip("rect(0 0 0 0)"),
            Some(ClipPathSpec::Inset {
                edges: [
                    LengthPct::Px(0.0),
                    LengthPct::Pct(100.0),
                    LengthPct::Pct(100.0),
                    LengthPct::Px(0.0)
                ],
                round: None,
                box_: None,
            })
        ));
        assert!(matches!(
            clip("polygon(50% 0, 100% 50%, 50% 100%)"),
            Some(ClipPathSpec::Polygon { points, .. }) if points.len() == 3
                && points[0] == (LengthPct::Pct(50.0), LengthPct::Px(0.0))
        ));
        assert!(clip("inset(0px round 1% 2% 3% 4% 5%)").is_none());
        assert!(clip("inset(10px round -20px)").is_none());
        assert!(clip("rect(0px 1% auto)").is_none());
        assert!(clip("circle(at)").is_none());
        assert!(clip("ellipse(3%)").is_none());
        assert!(clip("ellipse(farthest-side at)").is_none());
        assert!(clip("polygon(, 0 0, 1px 1px)").is_none());
    }

    #[test]
    fn parses_clip_path_positions_boxes_and_serialization() {
        let mut pool = StylePool::new();
        let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
        let spec = parse_clip_path("circle(4% at top right)", &ctx, &limits, &mut pool).unwrap();
        assert_eq!(write_clip_path(&pool, Some(&spec)), "circle(4% at 100% 0%)");
        let spec =
            parse_clip_path("circle(7% at 8% 9%) border-box", &ctx, &limits, &mut pool).unwrap();
        assert_eq!(write_clip_path(&pool, Some(&spec)), "circle(7% at 8% 9%)");
        let spec = parse_clip_path("padding-box", &ctx, &limits, &mut pool).unwrap();
        assert_eq!(write_clip_path(&pool, Some(&spec)), "padding-box");
        let spec = parse_clip_path(
            "xywh(0px 1% 2px 0.5em round 0px 1px 2em)",
            &ctx,
            &limits,
            &mut pool,
        )
        .unwrap();
        assert_eq!(
            write_clip_path(&pool, Some(&spec)),
            "inset(1% calc(100% - 2px) calc(99% - 8px) 0px round 0px 1px 32px)"
        );
        let spec = parse_clip_path(
            "xywh(calc(0px) calc(1px + 1%) calc(2px + 2%) calc(3px + 3%))",
            &ctx,
            &limits,
            &mut pool,
        )
        .unwrap();
        assert_eq!(
            write_clip_path(&pool, Some(&spec)),
            "inset(calc(1% + 1px) calc(98% - 2px) calc(96% - 4px) 0px)"
        );
        let spec = parse_clip_path("rect(0 1% 2px 0.5em)", &ctx, &limits, &mut pool).unwrap();
        assert_eq!(
            write_clip_path(&pool, Some(&spec)),
            "inset(0px 99% calc(100% - 2px) 8px)"
        );
        let spec = parse_clip_path("url(https://example.com/)", &ctx, &limits, &mut pool).unwrap();
        assert_eq!(
            write_clip_path(&pool, Some(&spec)),
            "url(\"https://example.com/\")"
        );
        assert_eq!(
            parse_position("top right", &ctx, &limits, &mut pool),
            Some((LengthPct::Pct(100.0), LengthPct::Pct(0.0)))
        );
        assert_eq!(
            parse_geometry_box("content-box"),
            Some(GeometryBox::ContentBox)
        );
    }

    #[test]
    fn parses_and_writes_shape_and_path_functions() {
        let mut pool = StylePool::new();
        let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
        let cases = [
            ("shape(from 0 0, line to 100% 100%)", "shape(from 0px 0px, line to 100% 100%)"),
            ("shape(evenodd from 20px 40px, move by 10px 5px, hline to left, vline to 5rem, curve to 50px 20px with 10px 30px from end / 12px 32px from start, smooth to center 20%, arc by 20px 20px of 10% 20% cw large rotate 0.52rad, close)", "shape(evenodd from 20px 40px, move by 10px 5px, hline to 0%, vline to 80px, curve to 50px 20px with 10px 30px from end / 12px 32px from start, smooth to 50% 20%, arc by 20px 20px of 10% 20% cw large rotate 29.7938deg, close)"),
            ("path(nonzero, 'M20,20h60 v60 h-60z M30,30 h40 v40 h-40z')", "path(\"M 20 20 H 80 V 80 H 20 Z M 30 30 H 70 V 70 H 30 Z\")"),
        ];
        for (input, expected) in cases {
            let spec = parse_clip_path(input, &ctx, &limits, &mut pool).unwrap();
            assert_eq!(write_clip_path(&pool, Some(&spec)), expected, "{input}");
        }
        let spec = parse_basic_shape("circle(4% at top right)", &ctx, &limits, &mut pool).unwrap();
        let mut out = String::new();
        assert!(write_basic_shape(&pool, &spec, &mut out));
        assert_eq!(out, "circle(4% at 100% 0%)");
    }

    #[test]
    fn shape_positions_reject_lone_side_offsets() {
        let mut pool = StylePool::new();
        let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
        for input in [
            "shape(from left 10px top, line to left top)",
            "shape(from left top 10px, line to left top)",
        ] {
            assert!(
                parse_clip_path(input, &ctx, &limits, &mut pool).is_none(),
                "{input}"
            );
        }
        for input in [
            "circle(at left 10px top)",
            "circle(at center top 10px)",
            "circle(at left 10px center)",
        ] {
            assert!(
                parse_basic_shape(input, &ctx, &limits, &mut pool).is_none(),
                "{input}"
            );
        }
        assert!(
            parse_offset_path_value("ray(45deg at left 10px top)", &ctx, &limits, &mut pool)
                .is_none()
        );
        let spec = parse_clip_path(
            "shape(from left 10px top 20px, line to left top)",
            &ctx,
            &limits,
            &mut pool,
        )
        .unwrap();
        assert_eq!(
            write_clip_path(&pool, Some(&spec)),
            "shape(from 10px 20px, line to 0% 0%)"
        );
        let spec =
            parse_basic_shape("circle(at left 10px top 20px)", &ctx, &limits, &mut pool).unwrap();
        let mut out = String::new();
        assert!(write_basic_shape(&pool, &spec, &mut out));
        assert_eq!(out, "circle(at 10px 20px)");
        assert_eq!(
            parse_position("left 10px", &ctx, &limits, &mut pool),
            Some((LengthPct::Pct(0.0), LengthPct::Px(10.0)))
        );
        assert_eq!(parse_position("top 10px", &ctx, &limits, &mut pool), None);
    }

    #[test]
    fn parses_clip_path_math_expressions() {
        let mut pool = StylePool::new();
        let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
        let input = "polygon(0 0, 0 100%, 100% 100%, 100% 0, min(100%, 50% + 1em / 2) 0, 50% calc(-1 * .5em), max(0%, 50% - 1em / 2) 0)";
        let Some(ClipPathSpec::Polygon { points, .. }) =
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
                radius: ShapeRadius::Length(LengthPct::Expr(_)),
                ..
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
                rx: ShapeRadius::Length(LengthPct::Expr(_)),
                ry: ShapeRadius::Length(LengthPct::Expr(_)),
                ..
            })
        ));
        assert!(
            matches!(parse_clip_path("inset(min(10px, 50%) 0 round max(10px, 5%))", &ctx, &limits, &mut pool), Some(ClipPathSpec::Inset { edges: [LengthPct::Expr(_), LengthPct::Px(0.0), _, _], round: Some(BorderRadius { widths, .. }), .. }) if matches!(widths[0], LengthPct::Expr(_)))
        );
        let negative = "circle(min(10px, 50% - 100px))";
        let Some(ClipPathSpec::Circle {
            radius: ShapeRadius::Length(LengthPct::Expr(id)),
            ..
        }) = parse_clip_path(negative, &ctx, &limits, &mut pool)
        else {
            panic!("mixed radius should be an expression");
        };
        assert_eq!(pool.resolve_calc_expr(id, 100.0), -50.0);
        assert!(parse_clip_path("circle(min(10px, 5))", &ctx, &limits, &mut pool).is_none());
    }

    #[test]
    fn keeps_calc_radii_expressions_unclamped() {
        let mut pool = StylePool::new();
        let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
        let cases = [
            ("circle(calc(-10% + 5px))", "circle(calc(-10% + 5px))"),
            (
                "ellipse(calc(-10% + 5px) calc(5px - 10%))",
                "ellipse(calc(-10% + 5px) calc(-10% + 5px))",
            ),
            (
                "inset(0 round calc(-10% + 5px))",
                "inset(0px round calc(-10% + 5px))",
            ),
            ("circle(calc(10px - 20px))", "circle(0px)"),
            ("ellipse(calc(-10%) 10px)", "ellipse(0% 10px)"),
            ("inset(0 round calc(-10%) 1px)", "inset(0px round 0% 1px)"),
        ];
        for (input, expected) in cases {
            let spec = parse_clip_path(input, &ctx, &limits, &mut pool).unwrap();
            assert_eq!(write_clip_path(&pool, Some(&spec)), expected, "{input}");
        }
        let invalid = ["circle(-5px)", "ellipse(-5px 10px)", "inset(0 round -5px)"];
        for input in invalid {
            assert!(
                parse_clip_path(input, &ctx, &limits, &mut pool).is_none(),
                "{input}"
            );
        }
    }

    fn split_tokens_reference<'a>(
        input: &'a str,
        sep: Sep,
        limits: &StyleLimits,
        keep_empty: bool,
    ) -> Option<Vec<&'a str>> {
        let bytes = input.as_bytes();
        let max_depth = usize::from(limits.max_nesting_depth);
        let ws = matches!(sep, Sep::Whitespace);
        let (mut out, mut depth, mut start, mut i) = (Vec::new(), 0usize, None, 0usize);
        let push = |out: &mut Vec<&'a str>, begin: Option<usize>, end: usize| {
            if let Some(b) = begin {
                out.extend(input.get(b..end));
            } else if keep_empty {
                out.extend(Some(""));
            }
        };
        while i < bytes.len() {
            let byte = bytes[i];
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
                if ws && depth == 0 && next_starts_token(bytes, i) {
                    push(&mut out, start.take(), i);
                }
            } else if depth == 0 && sep.hit(byte) {
                push(&mut out, start.take(), i);
                i += 1;
            } else if ws && depth == 0 && matches!(byte, b'"' | b'\'') {
                if let Some(begin) = start.take() {
                    out.extend(input.get(begin..i));
                }
                let begin = i;
                i = skip_quoted(bytes, i);
                if next_starts_token(bytes, i) {
                    out.extend(input.get(begin..i));
                } else {
                    start = Some(begin);
                }
            } else if ws && depth == 0 && start.is_some() && byte == b'#' {
                push(&mut out, start.take(), i);
                start = Some(i);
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
        push(&mut out, start, bytes.len());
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
            "a", "b", "1", "e", ",", " ", "(", ")", "\t", "\n", "\r", "\x0b", "é", "/", "#", "+",
            ".", "\"", "'", "\\",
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
    fn polygon_vertices_keep_items_above_the_old_cap_and_url_serialization_escapes() {
        let ctx = EvalContext::default();
        let limits = StyleLimits::default();
        let count = 16_385;
        let over = format!("polygon({})", vec!["0 0"; count].join(","));
        let mut pool = StylePool::new();
        let spec = parse_clip_path(&over, &ctx, &limits, &mut pool).expect("many vertices");
        let ClipPathSpec::Polygon { points, .. } = spec else {
            panic!("expected polygon");
        };
        assert_eq!(points.len(), count);
        let plain = write_clip_path(
            &pool,
            Some(&ClipPathSpec::Url("https://example.com/".into())),
        );
        assert_eq!(plain, "url(\"https://example.com/\")");
        let escaped = write_clip_path(&pool, Some(&ClipPathSpec::Url("x\\\n); }".into())));
        assert!(!escaped.contains('\n'));
    }

    #[test]
    fn url_escapes_decode_once_and_round_trip() {
        let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
        let mut pool = StylePool::new();
        let spec = parse_clip_path("url(\"a\\62 c\")", &ctx, &limits, &mut pool).expect("url");
        let ClipPathSpec::Url(url) = &spec else {
            panic!("expected a url");
        };
        assert_eq!(url, "abc");
        let text = write_clip_path(&pool, Some(&spec));
        assert_eq!(text, "url(\"abc\")");
        let again = parse_clip_path(&text, &ctx, &limits, &mut pool).expect("url");
        assert_eq!(again, spec);
        // Unquoted escapes are accepted and decoded.
        let unquoted = parse_clip_path("url(a\\62 c)", &ctx, &limits, &mut pool).expect("url");
        assert_eq!(unquoted, ClipPathSpec::Url("abc".into()));
        let spaced = parse_clip_path("url(a\\ b)", &ctx, &limits, &mut pool).expect("url");
        assert_eq!(spaced, ClipPathSpec::Url("a b".into()));
        // An unescaped space or an unterminated string stays invalid.
        assert!(parse_clip_path("url(a b)", &ctx, &limits, &mut pool).is_none());
        assert!(parse_clip_path("url(\"a\\\")", &ctx, &limits, &mut pool).is_none());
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
        let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
        let mut pool = StylePool::new();
        let spec = parse_clip_path("xywh(3e38px 0 3e38px 0)", &ctx, &limits, &mut pool)
            .expect("xywh parses");
        let ClipPathSpec::Inset { edges, round, box_ } = spec else {
            panic!("expected inset");
        };
        for edge in edges {
            if let LengthPct::Calc { px, pct } = edge {
                assert!(px.is_finite() && pct.is_finite(), "edge {px}, {pct}");
            }
        }
        let text = write_clip_path(&pool, Some(&ClipPathSpec::Inset { edges, round, box_ }));
        assert!(!text.contains("infinity"), "text={text}");
        let count = 16_385;
        let over = vec!["a"; count].join(",");
        assert_eq!(
            split_tokens(&over, Sep::Comma, &limits, true).map(|v| v.len()),
            Some(count)
        );
        assert!(parse_clip_path("xywh(1px 2px 3px 4px)", &ctx, &limits, &mut pool).is_some());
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
