// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parsing and 2D composition for box-shadow, text-shadow, and transform.

use std::f32::consts::PI;

use smallvec::SmallVec;

use crate::computed::types::{LengthPct, Rgba8};
use crate::limits::StyleLimits;
use crate::values::calc::{parse_length_or_pct, strip_suffix_ci, EvalContext, ResolvedLengthPct};
use crate::values::color::{parse_color, ColorValue};

/// One parsed box-shadow layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Option<Rgba8>,
    pub inset: bool,
}

/// One parsed text-shadow layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub color: Option<Rgba8>,
}

/// One transform function in a transform list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TransformOp {
    Translate(LengthPct, LengthPct),
    TranslateX(LengthPct),
    TranslateY(LengthPct),
    Scale(f32, f32),
    ScaleX(f32),
    ScaleY(f32),
    Rotate(f32),
    Skew(f32, f32),
    SkewX(f32),
    SkewY(f32),
    Matrix([f32; 6]),
    Perspective(f32),
}

fn split_top_level(input: &str, sep: char) -> SmallVec<[&str; 4]> {
    let mut parts = SmallVec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            c if c == sep && depth == 0 => {
                parts.push(input[start..idx].trim_ascii());
                start = idx + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(input[start..].trim_ascii());
    parts
}

// Streaming whitespace tokenizer that keeps parenthesised groups together.
struct WsTokens<'a> {
    input: &'a str,
    pos: usize,
}

fn ws_tokens(input: &str) -> WsTokens<'_> {
    WsTokens { input, pos: 0 }
}

impl<'a> Iterator for WsTokens<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let input = self.input;
        let bytes = input.as_bytes();
        while self.pos < bytes.len() && bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
        let start = self.pos;
        let mut depth = 0usize;
        while self.pos < bytes.len() {
            let byte = bytes[self.pos];
            if byte == b'(' {
                depth += 1;
            } else if byte == b')' {
                depth = depth.saturating_sub(1);
            } else if depth == 0 && byte.is_ascii_whitespace() {
                break;
            }
            self.pos += 1;
        }
        if start == self.pos {
            return None;
        }
        input.get(start..self.pos)
    }
}

fn parse_length_pct_arg(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<LengthPct> {
    Some(
        match parse_length_or_pct(input.trim_ascii(), ctx, limits)? {
            ResolvedLengthPct::Px(px) => LengthPct::Px(px),
            ResolvedLengthPct::Pct(pct) => LengthPct::Pct(pct),
            ResolvedLengthPct::Calc { px, pct } => LengthPct::Calc { px, pct },
        },
    )
}

fn resolve_px_arg(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let value = match parse_length_or_pct(input.trim_ascii(), ctx, limits)? {
        ResolvedLengthPct::Px(px) => px,
        ResolvedLengthPct::Calc { px, pct: 0.0 } => px,
        _ => return None,
    };
    value.is_finite().then_some(value)
}

fn parse_finite(input: &str) -> Option<f32> {
    let value = input.trim_ascii().parse::<f32>().ok()?;
    value.is_finite().then_some(value)
}

fn parse_scale_factor(input: &str) -> Option<f32> {
    let s = input.trim_ascii();
    let (number, scale) = s.strip_suffix('%').map_or((s, 1.0), |n| (n, 0.01));
    parse_finite(number).map(|value| value * scale)
}

fn parse_angle(input: &str) -> Option<f32> {
    let s = input.trim_ascii();
    let units = [
        ("deg", 1.0),
        ("grad", 0.9),
        ("rad", 180.0 / PI),
        ("turn", 360.0),
    ];
    for (unit, factor) in units {
        if let Some(number) = strip_suffix_ci(s, unit) {
            return parse_finite(number).map(|v| v * factor);
        }
    }
    parse_finite(s).filter(|value| *value == 0.0)
}

#[inline(never)]
fn parse_shadow_layers(
    input: &str,
    ctx: &EvalContext,
    dark_mode: bool,
    limits: &StyleLimits,
    allow_inset: bool,
    max_lengths: usize,
) -> Option<Vec<BoxShadow>> {
    let s = input.trim_ascii();
    if s.is_empty() {
        return None;
    }
    if s.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let parts = split_top_level(s, ',');
    if parts.len() > limits.max_tokens.max(1) {
        return None;
    }
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        let (mut inset, mut color, mut lengths) = (false, None, SmallVec::<[f32; 4]>::new());
        for token in ws_tokens(part) {
            if token.eq_ignore_ascii_case("inset") {
                if !allow_inset {
                    return None;
                }
                inset = true;
            } else if let Some(value) = parse_color(token, dark_mode) {
                color = match value {
                    ColorValue::Rgba(rgba) => Some(Rgba8(rgba)),
                    _ => None,
                };
            } else {
                lengths.push(resolve_px_arg(token, ctx, limits)?);
                if lengths.len() > max_lengths {
                    return None;
                }
            }
        }
        if !(2..=max_lengths).contains(&lengths.len()) {
            return None;
        }
        let blur = lengths.get(2).copied().unwrap_or(0.0);
        if blur < 0.0 {
            return None;
        }
        let shadow = BoxShadow {
            offset_x: *lengths.first()?,
            offset_y: *lengths.get(1)?,
            blur,
            spread: lengths.get(3).copied().unwrap_or(0.0),
            color,
            inset,
        };
        out.push(shadow);
    }
    Some(out)
}

/// Parse a box-shadow value into its layers. `none` yields an empty list.
#[cold]
#[inline(never)]
pub fn parse_box_shadows(
    input: &str,
    ctx: &EvalContext,
    dark_mode: bool,
    limits: &StyleLimits,
) -> Option<Vec<BoxShadow>> {
    parse_shadow_layers(input, ctx, dark_mode, limits, true, 4)
}

/// Parse a text-shadow value into its layers. `none` yields an empty list.
#[cold]
#[inline(never)]
pub fn parse_text_shadows(
    input: &str,
    ctx: &EvalContext,
    dark_mode: bool,
    limits: &StyleLimits,
) -> Option<Vec<TextShadow>> {
    let layers = parse_shadow_layers(input, ctx, dark_mode, limits, false, 3)?;
    let shadows = layers.into_iter().map(|s| TextShadow {
        offset_x: s.offset_x,
        offset_y: s.offset_y,
        blur: s.blur,
        color: s.color,
    });
    Some(shadows.collect())
}

fn single_arg(args: &str) -> Option<&str> {
    let parts = split_top_level(args, ',');
    match parts.as_slice() {
        [value] if !value.is_empty() => Some(*value),
        _ => None,
    }
}

fn pair_args(args: &str) -> Option<(&str, Option<&str>)> {
    let parts = split_top_level(args, ',');
    match parts.as_slice() {
        [x] => Some((*x, None)),
        [x, y] => Some((*x, Some(*y))),
        _ => None,
    }
}

const TRANSFORM_NAMES: [&str; 12] = [
    "translate",
    "translatex",
    "translatey",
    "scale",
    "scalex",
    "scaley",
    "rotate",
    "skew",
    "skewx",
    "skewy",
    "matrix",
    "perspective",
];

fn canonical_transform(name: &str) -> Option<&'static str> {
    TRANSFORM_NAMES
        .into_iter()
        .find(|option| name.eq_ignore_ascii_case(option))
}

#[cold]
#[inline(never)]
fn parse_transform_op(
    name: &str,
    args: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<TransformOp> {
    match canonical_transform(name)? {
        "translate" => {
            let (x, y) = pair_args(args)?;
            let x = parse_length_pct_arg(x, ctx, limits)?;
            let y = y.map_or(Some(LengthPct::Px(0.0)), |v| {
                parse_length_pct_arg(v, ctx, limits)
            })?;
            Some(TransformOp::Translate(x, y))
        }
        "translatex" => Some(TransformOp::TranslateX(parse_length_pct_arg(
            single_arg(args)?,
            ctx,
            limits,
        )?)),
        "translatey" => Some(TransformOp::TranslateY(parse_length_pct_arg(
            single_arg(args)?,
            ctx,
            limits,
        )?)),
        "scale" => {
            let (x, y) = pair_args(args)?;
            let x = parse_scale_factor(x)?;
            Some(TransformOp::Scale(
                x,
                y.map_or(Some(x), parse_scale_factor)?,
            ))
        }
        "scalex" => Some(TransformOp::ScaleX(parse_scale_factor(single_arg(args)?)?)),
        "scaley" => Some(TransformOp::ScaleY(parse_scale_factor(single_arg(args)?)?)),
        "rotate" => Some(TransformOp::Rotate(parse_angle(single_arg(args)?)?)),
        "skew" => {
            let (x, y) = pair_args(args)?;
            let x = parse_angle(x)?;
            Some(TransformOp::Skew(x, y.map_or(Some(0.0), parse_angle)?))
        }
        "skewx" => Some(TransformOp::SkewX(parse_angle(single_arg(args)?)?)),
        "skewy" => Some(TransformOp::SkewY(parse_angle(single_arg(args)?)?)),
        "matrix" => {
            let parts = split_top_level(args, ',');
            if parts.len() != 6 {
                return None;
            }
            let mut matrix = [0.0; 6];
            for (slot, text) in matrix.iter_mut().zip(parts) {
                *slot = parse_finite(text)?;
            }
            Some(TransformOp::Matrix(matrix))
        }
        "perspective" => {
            let distance = resolve_px_arg(single_arg(args)?, ctx, limits)?;
            (distance > 0.0).then_some(TransformOp::Perspective(distance))
        }
        _ => None,
    }
}

/// Parse a transform list. `none` yields an empty list.
#[cold]
#[inline(never)]
pub fn parse_transform_list(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<Vec<TransformOp>> {
    let s = input.trim_ascii();
    if s.is_empty() {
        return None;
    }
    if s.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let mut ops = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        if ops.len() >= limits.max_tokens.max(1) {
            return None;
        }
        let open = rest.find('(')?;
        let name = rest[..open].trim_ascii();
        if name.is_empty() || name.bytes().any(|b| b.is_ascii_whitespace()) {
            return None;
        }
        let mut depth = 0usize;
        let mut close = None;
        for (i, ch) in rest[open..].char_indices() {
            depth = match ch {
                '(' => depth + 1,
                ')' => depth.checked_sub(1)?,
                _ => depth,
            };
            if depth == 0 {
                close = Some(open + i);
                break;
            }
        }
        let close = close?;
        ops.push(parse_transform_op(
            name,
            &rest[open + 1..close],
            ctx,
            limits,
        )?);
        rest = rest[close + 1..].trim_ascii();
    }
    Some(ops)
}

fn op_matrix(op: &TransformOp, box_w: f32, box_h: f32) -> [f32; 6] {
    let len = |value: LengthPct, basis: f32| match value {
        LengthPct::Px(px) => px,
        LengthPct::Pct(pct) => pct * 0.01 * basis,
        LengthPct::Calc { px, pct } => px + pct * 0.01 * basis,
        LengthPct::Expr(_) => 0.0,
    };
    let translate = |x: f32, y: f32| [1.0, 0.0, 0.0, 1.0, x, y];
    let skew = |ax: f32, ay: f32| {
        [
            1.0,
            ay.to_radians().tan(),
            ax.to_radians().tan(),
            1.0,
            0.0,
            0.0,
        ]
    };
    let rotate = |deg: f32| {
        let (s, c) = deg.to_radians().sin_cos();
        [c, s, -s, c, 0.0, 0.0]
    };
    match *op {
        TransformOp::Translate(x, y) => translate(len(x, box_w), len(y, box_h)),
        TransformOp::TranslateX(x) => translate(len(x, box_w), 0.0),
        TransformOp::TranslateY(y) => translate(0.0, len(y, box_h)),
        TransformOp::Scale(x, y) => [x, 0.0, 0.0, y, 0.0, 0.0],
        TransformOp::ScaleX(x) => [x, 0.0, 0.0, 1.0, 0.0, 0.0],
        TransformOp::ScaleY(y) => [1.0, 0.0, 0.0, y, 0.0, 0.0],
        TransformOp::Rotate(deg) => rotate(deg),
        TransformOp::Skew(ax, ay) => skew(ax, ay),
        TransformOp::SkewX(ax) => skew(ax, 0.0),
        TransformOp::SkewY(ay) => skew(0.0, ay),
        TransformOp::Matrix(matrix) => matrix,
        TransformOp::Perspective(_) => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    }
}

fn multiply_2d(lhs: [f32; 6], rhs: [f32; 6]) -> [f32; 6] {
    [
        lhs[0] * rhs[0] + lhs[2] * rhs[1],
        lhs[1] * rhs[0] + lhs[3] * rhs[1],
        lhs[0] * rhs[2] + lhs[2] * rhs[3],
        lhs[1] * rhs[2] + lhs[3] * rhs[3],
        lhs[0] * rhs[4] + lhs[2] * rhs[5] + lhs[4],
        lhs[1] * rhs[4] + lhs[3] * rhs[5] + lhs[5],
    ]
}

/// Compose transform operations into a 2D affine matrix [a, b, c, d, e, f].
pub fn compose_2d_matrix(ops: &[TransformOp], box_w: f32, box_h: f32) -> [f32; 6] {
    let mut result = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for op in ops {
        result = multiply_2d(result, op_matrix(op, box_w, box_h));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> EvalContext {
        EvalContext::default()
    }

    fn limits() -> StyleLimits {
        StyleLimits::default()
    }

    #[test]
    fn parses_multiple_box_shadows() {
        let input = "1px 2px 3px 4px red, inset 0 0 5px rgba(0, 0, 0, 0.5)";
        let shadows = parse_box_shadows(input, &ctx(), false, &limits()).unwrap();
        assert_eq!(shadows.len(), 2);
        assert_eq!(shadows[0].offset_x, 1.0);
        assert_eq!(shadows[0].spread, 4.0);
        assert_eq!(shadows[0].color, Some(Rgba8::rgba(255, 0, 0, 255)));
        assert!(!shadows[0].inset);
        assert!(shadows[1].inset);
        assert_eq!(shadows[1].blur, 5.0);
    }

    #[test]
    fn accepts_inset_keyword_anywhere() {
        let input = "red 1px 2px inset 3px";
        let shadows = parse_box_shadows(input, &ctx(), false, &limits()).unwrap();
        assert_eq!(shadows.len(), 1);
        assert!(shadows[0].inset);
        assert_eq!(shadows[0].blur, 3.0);
    }

    #[test]
    fn rejects_negative_blur() {
        assert!(parse_box_shadows("0 0 -1px red", &ctx(), false, &limits()).is_none());
        assert!(parse_text_shadows("0 0 -2px red", &ctx(), false, &limits()).is_none());
    }

    #[test]
    fn composes_translate_scale_rotate() {
        let ops = parse_transform_list(
            "translate(10px, 20px) scale(2) rotate(90deg)",
            &ctx(),
            &limits(),
        )
        .unwrap();
        let matrix = compose_2d_matrix(&ops, 100.0, 100.0);
        let expected = [0.0, 2.0, -2.0, 0.0, 10.0, 20.0];
        for (actual, wanted) in matrix.iter().zip(expected.iter()) {
            assert!((actual - wanted).abs() < 1e-4);
        }
    }
}
