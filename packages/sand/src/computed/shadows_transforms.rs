// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parsing and 2D composition for box-shadow, text-shadow, and transform.

use crate::inline_vec::InlineVec;

use super::serialize::{write_calc_node, write_lp};
use super::shapes::{
    finite_f32, parse_angle_deg, parse_px_length, parse_px_nonneg, single_arg, split_tokens, Sep,
};
use crate::cascade::apply::parse::resolve_color_ref;
use crate::computed::types::{canon_f32, finite, is_zero_len, ColorRef, LengthPct};
use crate::computed::StylePool;
use crate::limits::StyleLimits;
use crate::values::calc::{eval_number, parse_length_or_pct_tree, CalcLength, CalcNode, EvalContext};
use crate::values::color::serialize::push_f32_css;

/// One parsed box-shadow layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: ColorRef,
    pub inset: bool,
}

/// One parsed text-shadow layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub color: ColorRef,
}

impl From<BoxShadow> for TextShadow {
    fn from(shadow: BoxShadow) -> Self {
        Self {
            offset_x: shadow.offset_x,
            offset_y: shadow.offset_y,
            blur: shadow.blur,
            color: shadow.color,
        }
    }
}

/// A translate argument: a resolved length-percentage or an unresolved tree.
#[derive(Clone, Debug, PartialEq)]
pub enum TransformLength {
    Lp(LengthPct),
    Expr(Box<CalcNode>),
}

/// One transform function in a transform list.
#[derive(Clone, Debug, PartialEq)]
pub enum TransformOp {
    Translate(TransformLength, TransformLength),
    TranslateX(TransformLength),
    TranslateY(TransformLength),
    TranslateZ(f32),
    Translate3D(TransformLength, TransformLength, f32),
    Scale(f32, f32),
    ScaleX(f32),
    ScaleY(f32),
    ScaleZ(f32),
    Scale3D(f32, f32, f32),
    Rotate(f32),
    RotateX(f32),
    RotateY(f32),
    RotateZ(f32),
    Rotate3D(f32, f32, f32, f32),
    Skew(f32, f32),
    SkewX(f32),
    SkewY(f32),
    Matrix([f32; 6]),
    Matrix3D([f32; 16]),
    Perspective(f32),
}

#[inline(never)]
fn parse_length_pct_arg(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<TransformLength> {
    let s = input.trim_ascii();
    if s == "0" || s == "-0" {
        return Some(TransformLength::Lp(LengthPct::Px(0.0)));
    }
    Some(match parse_length_or_pct_tree(s, ctx, limits)? {
        CalcLength::Px(px) if px.is_finite() => TransformLength::Lp(LengthPct::Px(px)),
        CalcLength::Pct(pct) if pct.is_finite() => TransformLength::Lp(LengthPct::Pct(pct)),
        CalcLength::Calc { px, pct } if px.is_finite() && pct.is_finite() => {
            TransformLength::Lp(LengthPct::Calc { px, pct })
        }
        CalcLength::Expr(node) => TransformLength::Expr(Box::new(node)),
        _ => return None,
    })
}

fn parse_finite(input: &str) -> Option<f32> {
    let value = crate::ascii::parse_css_f32(input.trim_ascii())?;
    value.is_finite().then_some(value)
}

#[inline(never)]
fn parse_number_arg(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let s = input.trim_ascii();
    if s.contains('(') {
        return eval_number(s, ctx, limits).and_then(finite_f32);
    }
    parse_finite(s)
}

#[inline(never)]
fn parse_scale_factor(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let s = input.trim_ascii();
    if s.contains('(') {
        if let Some(number) = eval_number(s, ctx, limits) {
            return finite_f32(number);
        }
        return match parse_length_or_pct_tree(s, ctx, limits)? {
            CalcLength::Pct(pct) => finite_f32(f64::from(pct) / 100.0),
            _ => None,
        };
    }
    let (number, scale) = s.strip_suffix('%').map_or((s, 1.0), |n| (n, 0.01));
    parse_finite(number).map(|value| value * scale)
}

#[inline(never)]
fn exact_args<'a, const N: usize>(args: &'a str, limits: &StyleLimits) -> Option<[&'a str; N]> {
    let parts = split_tokens(args, Sep::Comma, limits, true)?;
    if parts.len() != N {
        return None;
    }
    let mut out = [""; N];
    for (slot, part) in out.iter_mut().zip(parts) {
        *slot = part;
    }
    Some(out)
}

#[inline(never)]
fn pair_args<'a>(args: &'a str, limits: &StyleLimits) -> Option<(&'a str, Option<&'a str>)> {
    let parts = split_tokens(args, Sep::Comma, limits, true)?;
    match parts.as_slice() {
        [x] => Some((*x, None)),
        [x, y] => Some((*x, Some(*y))),
        _ => None,
    }
}

#[inline(never)]
fn parse_matrix<const N: usize>(
    args: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<[f32; N]> {
    let parts = exact_args::<N>(args, limits)?;
    let mut matrix = [0.0; N];
    for (slot, text) in matrix.iter_mut().zip(parts) {
        *slot = parse_number_arg(text, ctx, limits)?;
    }
    Some(matrix)
}

#[inline(never)]
fn parse_scale3(args: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<(f32, f32, f32)> {
    let [x, y, z] = exact_args::<3>(args, limits)?;
    Some((
        parse_scale_factor(x, ctx, limits)?,
        parse_scale_factor(y, ctx, limits)?,
        parse_scale_factor(z, ctx, limits)?,
    ))
}

fn try_shadow_lengths(
    tokens: &[&str],
    ctx: &EvalContext,
    limits: &StyleLimits,
    max_lengths: usize,
) -> Option<(f32, f32, f32, f32, usize)> {
    let offset_x = parse_px_length(tokens.first()?, ctx, limits)?;
    let offset_y = parse_px_length(tokens.get(1)?, ctx, limits)?;
    let (mut blur, mut spread, mut used) = (0.0, 0.0, 2);
    if let Some(value) = tokens
        .get(2)
        .and_then(|token| parse_px_nonneg(token, ctx, limits))
    {
        blur = value;
        used = 3;
        if max_lengths >= 4 {
            if let Some(value) = tokens
                .get(3)
                .and_then(|token| parse_px_length(token, ctx, limits))
            {
                spread = value;
                used = 4;
            }
        }
    }
    Some((offset_x, offset_y, blur, spread, used))
}

/// Splits one shadow layer on top-level whitespace into at most eight tokens.
fn shadow_layer_tokens<'a>(layer: &'a str, limits: &StyleLimits) -> Option<InlineVec<&'a str, 4>> {
    let tokens = split_tokens(layer, Sep::Whitespace, limits, false)?;
    if tokens.is_empty() || tokens.len() > 8 {
        return None;
    }
    Some(tokens)
}

/// Caps the pre-sized capacity of a parsed shadow or transform list.
const PRESIZE_CAP: usize = 32;

/// Counts `target` bytes at paren depth zero, capped at `cap`.
fn count_top_level(input: &str, target: u8, cap: usize) -> usize {
    let (mut depth, mut count) = (0usize, 0usize);
    for &byte in input.as_bytes() {
        if byte == target && depth == 0 {
            count += 1;
            if count >= cap {
                return cap;
            }
        }
        depth = match byte {
            b'(' => depth + 1,
            b')' => depth.saturating_sub(1),
            _ => depth,
        };
    }
    count
}

fn parse_shadow_layers<T: From<BoxShadow>>(
    input: &str,
    ctx: &EvalContext,
    dark_mode: bool,
    limits: &StyleLimits,
    pool: &mut StylePool,
    allow_inset: bool,
    max_lengths: usize,
) -> Option<Vec<T>> {
    let s = input.trim_ascii();
    if s.is_empty() {
        return None;
    }
    if crate::ascii::eq_ci(s, "none") {
        return Some(Vec::new());
    }
    let layers = split_tokens(s, Sep::Comma, limits, true)?;
    let mut out: Vec<T> = Vec::with_capacity(layers.len());
    for layer in layers {
        let tokens = shadow_layer_tokens(layer, limits)?;
        let (mut inset, mut color, mut color_set, mut lengths) =
            (false, ColorRef::CURRENT, false, None);
        let mut idx = 0;
        while idx < tokens.len() {
            let token = tokens[idx];
            if allow_inset && !inset && crate::ascii::eq_ci(token, "inset") {
                inset = true;
                idx += 1;
                continue;
            }
            if lengths.is_none() {
                if let Some((x, y, blur, spread, used)) =
                    try_shadow_lengths(&tokens[idx..], ctx, limits, max_lengths)
                {
                    lengths = Some((x, y, blur, spread));
                    idx += used;
                    continue;
                }
            }
            if !color_set {
                if let Some(value) =
                    resolve_color_ref(token, dark_mode, ColorRef::BLACK, ctx, limits, pool)
                {
                    color = value;
                    color_set = true;
                    idx += 1;
                    continue;
                }
            }
            break;
        }
        if idx != tokens.len() {
            return None;
        }
        let (offset_x, offset_y, blur, spread) = lengths?;
        let shadow = BoxShadow {
            offset_x,
            offset_y,
            blur,
            spread,
            color,
            inset,
        }
        .into();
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
    pool: &mut StylePool,
) -> Option<Vec<BoxShadow>> {
    parse_shadow_layers(input, ctx, dark_mode, limits, pool, true, 4)
}

/// Parse a text-shadow value into its layers. `none` yields an empty list.
#[cold]
#[inline(never)]
pub fn parse_text_shadows(
    input: &str,
    ctx: &EvalContext,
    dark_mode: bool,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<Vec<TextShadow>> {
    parse_shadow_layers(input, ctx, dark_mode, limits, pool, false, 3)
}

#[derive(Clone, Copy)]
enum OneArgOp {
    Angle(fn(f32) -> TransformOp),
    Scale(fn(f32) -> TransformOp),
    LengthPct(fn(TransformLength) -> TransformOp),
    Px(fn(f32) -> TransformOp),
}

#[derive(Clone, Copy)]
enum MultiOp {
    Translate,
    Translate3D,
    Scale,
    Scale3D,
    Rotate3D,
    Skew,
    Matrix,
    Matrix3D,
    Perspective,
}

#[derive(Clone, Copy)]
enum TransformKind {
    OneArg(OneArgOp),
    Multi(MultiOp),
}

const TRANSFORM_TABLE: [(&str, TransformKind); 21] = [
    ("translate", TransformKind::Multi(MultiOp::Translate)),
    (
        "translatex",
        TransformKind::OneArg(OneArgOp::LengthPct(TransformOp::TranslateX)),
    ),
    (
        "translatey",
        TransformKind::OneArg(OneArgOp::LengthPct(TransformOp::TranslateY)),
    ),
    (
        "translatez",
        TransformKind::OneArg(OneArgOp::Px(TransformOp::TranslateZ)),
    ),
    ("translate3d", TransformKind::Multi(MultiOp::Translate3D)),
    ("scale", TransformKind::Multi(MultiOp::Scale)),
    (
        "scalex",
        TransformKind::OneArg(OneArgOp::Scale(TransformOp::ScaleX)),
    ),
    (
        "scaley",
        TransformKind::OneArg(OneArgOp::Scale(TransformOp::ScaleY)),
    ),
    (
        "scalez",
        TransformKind::OneArg(OneArgOp::Scale(TransformOp::ScaleZ)),
    ),
    ("scale3d", TransformKind::Multi(MultiOp::Scale3D)),
    (
        "rotate",
        TransformKind::OneArg(OneArgOp::Angle(TransformOp::Rotate)),
    ),
    (
        "rotatex",
        TransformKind::OneArg(OneArgOp::Angle(TransformOp::RotateX)),
    ),
    (
        "rotatey",
        TransformKind::OneArg(OneArgOp::Angle(TransformOp::RotateY)),
    ),
    (
        "rotatez",
        TransformKind::OneArg(OneArgOp::Angle(TransformOp::RotateZ)),
    ),
    ("rotate3d", TransformKind::Multi(MultiOp::Rotate3D)),
    ("skew", TransformKind::Multi(MultiOp::Skew)),
    (
        "skewx",
        TransformKind::OneArg(OneArgOp::Angle(TransformOp::SkewX)),
    ),
    (
        "skewy",
        TransformKind::OneArg(OneArgOp::Angle(TransformOp::SkewY)),
    ),
    ("matrix", TransformKind::Multi(MultiOp::Matrix)),
    ("matrix3d", TransformKind::Multi(MultiOp::Matrix3D)),
    ("perspective", TransformKind::Multi(MultiOp::Perspective)),
];

#[cold]
#[inline(never)]
fn parse_transform_op(
    name: &str,
    args: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<TransformOp> {
    let (_, kind) = TRANSFORM_TABLE
        .iter()
        .find(|(option, _)| crate::ascii::eq_ci(name, option))?;
    match *kind {
        TransformKind::OneArg(op) => parse_one_arg(op, args, ctx, limits),
        TransformKind::Multi(op) => parse_multi_op(op, args, ctx, limits),
    }
}

#[inline(never)]
fn parse_one_arg(
    op: OneArgOp,
    args: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<TransformOp> {
    let arg = single_arg(args, limits)?;
    Some(match op {
        OneArgOp::Angle(ctor) => ctor(parse_angle_deg(arg, ctx, limits)?),
        OneArgOp::Scale(ctor) => ctor(parse_scale_factor(arg, ctx, limits)?),
        OneArgOp::LengthPct(ctor) => ctor(parse_length_pct_arg(arg, ctx, limits)?),
        OneArgOp::Px(ctor) => ctor(parse_px_length(arg, ctx, limits)?),
    })
}

#[inline(never)]
fn parse_multi_op(
    op: MultiOp,
    args: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<TransformOp> {
    match op {
        MultiOp::Translate => {
            let (x, y) = pair_args(args, limits)?;
            let x = parse_length_pct_arg(x, ctx, limits)?;
            let y = match y {
                Some(v) => parse_length_pct_arg(v, ctx, limits)?,
                None => TransformLength::Lp(LengthPct::Px(0.0)),
            };
            Some(TransformOp::Translate(x, y))
        }
        MultiOp::Translate3D => {
            let [x, y, z] = exact_args::<3>(args, limits)?;
            Some(TransformOp::Translate3D(
                parse_length_pct_arg(x, ctx, limits)?,
                parse_length_pct_arg(y, ctx, limits)?,
                parse_px_length(z, ctx, limits)?,
            ))
        }
        MultiOp::Scale => {
            let (x, y) = pair_args(args, limits)?;
            let x = parse_scale_factor(x, ctx, limits)?;
            let y = match y {
                Some(v) => parse_scale_factor(v, ctx, limits)?,
                None => x,
            };
            Some(TransformOp::Scale(x, y))
        }
        MultiOp::Scale3D => {
            let (x, y, z) = parse_scale3(args, ctx, limits)?;
            Some(TransformOp::Scale3D(x, y, z))
        }
        MultiOp::Rotate3D => {
            let [x, y, z, a] = exact_args::<4>(args, limits)?;
            Some(TransformOp::Rotate3D(
                parse_number_arg(x, ctx, limits)?,
                parse_number_arg(y, ctx, limits)?,
                parse_number_arg(z, ctx, limits)?,
                parse_angle_deg(a, ctx, limits)?,
            ))
        }
        MultiOp::Skew => {
            let (x, y) = pair_args(args, limits)?;
            let x = parse_angle_deg(x, ctx, limits)?;
            let y = match y {
                Some(v) => parse_angle_deg(v, ctx, limits)?,
                None => 0.0,
            };
            Some(TransformOp::Skew(x, y))
        }
        MultiOp::Matrix => Some(TransformOp::Matrix(parse_matrix::<6>(args, ctx, limits)?)),
        MultiOp::Matrix3D => Some(TransformOp::Matrix3D(parse_matrix::<16>(
            args, ctx, limits,
        )?)),
        MultiOp::Perspective => {
            let arg = single_arg(args, limits)?;
            if crate::ascii::eq_ci(arg, "none") {
                return Some(TransformOp::Perspective(f32::INFINITY));
            }
            Some(TransformOp::Perspective(parse_px_nonneg(arg, ctx, limits)?))
        }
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
    if crate::ascii::eq_ci(s, "none") {
        return Some(Vec::new());
    }
    let max_depth = usize::from(limits.max_nesting_depth);
    let mut ops = Vec::with_capacity(count_top_level(s, b'(', PRESIZE_CAP));
    let mut rest = s;
    while !rest.is_empty() {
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
            (depth <= max_depth).then_some(())?;
            if depth == 0 {
                close = Some(open + i);
                break;
            }
        }
        let close = close?;
        let op = parse_transform_op(name, &rest[open + 1..close], ctx, limits)?;
        ops.push(op);
        rest = rest[close + 1..].trim_ascii();
    }
    Some(ops)
}

fn transform_len_px(value: &TransformLength, basis: f32) -> f32 {
    match value {
        TransformLength::Lp(LengthPct::Px(px)) => *px,
        TransformLength::Lp(LengthPct::Pct(pct)) => *pct * 0.01 * basis,
        TransformLength::Lp(LengthPct::Calc { px, pct }) => *px + *pct * 0.01 * basis,
        TransformLength::Lp(LengthPct::Expr(_)) => 0.0,
        TransformLength::Expr(node) => node.resolve(basis, 0.0),
    }
}

fn op_matrix(op: &TransformOp, box_w: f32, box_h: f32) -> [f32; 6] {
    let len = transform_len_px;
    let translate = |x: f32, y: f32| [1.0, 0.0, 0.0, 1.0, x, y];
    let skew = |ax: f32, ay: f32| {
        [
            1.0,
            (ay.to_radians() as f64).tan() as f32,
            (ax.to_radians() as f64).tan() as f32,
            1.0,
            0.0,
            0.0,
        ]
    };
    let rotate = |deg: f32| {
        let (s, c) = (deg.to_radians() as f64).sin_cos();
        let (s, c) = (s as f32, c as f32);
        [c, s, -s, c, 0.0, 0.0]
    };
    let identity = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    match op {
        TransformOp::Translate(x, y) => translate(len(x, box_w), len(y, box_h)),
        TransformOp::TranslateX(x) => translate(len(x, box_w), 0.0),
        TransformOp::TranslateY(y) => translate(0.0, len(y, box_h)),
        TransformOp::Translate3D(x, y, _) => translate(len(x, box_w), len(y, box_h)),
        TransformOp::TranslateZ(_)
        | TransformOp::ScaleZ(_)
        | TransformOp::RotateX(_)
        | TransformOp::RotateY(_)
        | TransformOp::Perspective(_) => identity,
        TransformOp::Scale(x, y) => [*x, 0.0, 0.0, *y, 0.0, 0.0],
        TransformOp::ScaleX(x) => [*x, 0.0, 0.0, 1.0, 0.0, 0.0],
        TransformOp::ScaleY(y) => [1.0, 0.0, 0.0, *y, 0.0, 0.0],
        TransformOp::Scale3D(x, y, _) => [*x, 0.0, 0.0, *y, 0.0, 0.0],
        TransformOp::Rotate(deg) | TransformOp::RotateZ(deg) => rotate(*deg),
        TransformOp::Rotate3D(ax, ay, az, deg) => {
            if *ax == 0.0 && *ay == 0.0 {
                rotate(if *az < 0.0 { -*deg } else { *deg })
            } else {
                identity
            }
        }
        TransformOp::Skew(ax, ay) => skew(*ax, *ay),
        TransformOp::SkewX(ax) => skew(*ax, 0.0),
        TransformOp::SkewY(ay) => skew(0.0, *ay),
        TransformOp::Matrix(matrix) => *matrix,
        TransformOp::Matrix3D(m) => [m[0], m[1], m[4], m[5], m[12], m[13]],
    }
}

pub(crate) fn identity4() -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]
}

fn op_matrix4(op: &TransformOp, box_w: f32, box_h: f32) -> [f32; 16] {
    let embed = |[a, b, c, d, e, f]: [f32; 6]| {
        [
            a, b, 0.0, 0.0, c, d, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, e, f, 0.0, 1.0,
        ]
    };
    match op {
        TransformOp::Translate(..)
        | TransformOp::TranslateX(_)
        | TransformOp::TranslateY(_)
        | TransformOp::Scale(..)
        | TransformOp::ScaleX(_)
        | TransformOp::ScaleY(_)
        | TransformOp::Rotate(_)
        | TransformOp::RotateZ(_)
        | TransformOp::Skew(..)
        | TransformOp::SkewX(_)
        | TransformOp::SkewY(_)
        | TransformOp::Matrix(_) => embed(op_matrix(op, box_w, box_h)),
        TransformOp::Matrix3D(m) => *m,
        TransformOp::TranslateZ(z) => {
            let mut m = identity4();
            m[14] = *z;
            m
        }
        TransformOp::Translate3D(x, y, z) => {
            let mut m = identity4();
            m[12] = transform_len_px(x, box_w);
            m[13] = transform_len_px(y, box_h);
            m[14] = *z;
            m
        }
        TransformOp::ScaleZ(z) => {
            let mut m = identity4();
            m[10] = *z;
            m
        }
        TransformOp::Scale3D(x, y, z) => {
            let mut m = identity4();
            m[0] = *x;
            m[5] = *y;
            m[10] = *z;
            m
        }
        TransformOp::RotateX(deg) => {
            let (s, c) = deg.to_radians().sin_cos();
            let mut m = identity4();
            m[5] = c;
            m[6] = s;
            m[9] = -s;
            m[10] = c;
            m
        }
        TransformOp::RotateY(deg) => {
            let (s, c) = deg.to_radians().sin_cos();
            let mut m = identity4();
            m[0] = c;
            m[2] = -s;
            m[8] = s;
            m[10] = c;
            m
        }
        TransformOp::Rotate3D(x, y, z, deg) => {
            let norm = (*x * *x + *y * *y + *z * *z).sqrt();
            if norm == 0.0 {
                return identity4();
            }
            let (x, y, z) = (*x / norm, *y / norm, *z / norm);
            let (s, c) = deg.to_radians().sin_cos();
            let t = 1.0 - c;
            let mut m = identity4();
            m[0] = t * x * x + c;
            m[1] = t * x * y + z * s;
            m[2] = t * x * z - y * s;
            m[4] = t * x * y - z * s;
            m[5] = t * y * y + c;
            m[6] = t * y * z + x * s;
            m[8] = t * x * z + y * s;
            m[9] = t * y * z - x * s;
            m[10] = t * z * z + c;
            m
        }
        TransformOp::Perspective(distance) => {
            let mut m = identity4();
            if distance.is_finite() {
                m[11] = -1.0 / *distance;
            }
            m
        }
    }
}

pub(crate) fn multiply_4x4(lhs: &[f32; 16], rhs: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for (row, out_row) in out.chunks_exact_mut(4).enumerate() {
        for (col, slot) in out_row.iter_mut().enumerate() {
            let sum = (0..4)
                .map(|k| lhs[row * 4 + k] * rhs[k * 4 + col])
                .sum::<f32>();
            *slot = finite(sum);
        }
    }
    out
}

pub(crate) fn compose_4d_matrix(ops: &[TransformOp], box_w: f32, box_h: f32) -> [f32; 16] {
    let mut result = identity4();
    for op in ops {
        result = multiply_4x4(&op_matrix4(op, box_w, box_h), &result);
    }
    result
}

fn multiply_2d(lhs: [f32; 6], rhs: [f32; 6]) -> [f32; 6] {
    [
        finite(lhs[0] * rhs[0] + lhs[2] * rhs[1]),
        finite(lhs[1] * rhs[0] + lhs[3] * rhs[1]),
        finite(lhs[0] * rhs[2] + lhs[2] * rhs[3]),
        finite(lhs[1] * rhs[2] + lhs[3] * rhs[3]),
        finite(lhs[0] * rhs[4] + lhs[2] * rhs[5] + lhs[4]),
        finite(lhs[1] * rhs[4] + lhs[3] * rhs[5] + lhs[5]),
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

pub fn write_transform(ops: &[TransformOp]) -> String {
    if ops.is_empty() {
        return "none".to_owned();
    }
    let matrix = compose_4d_matrix(ops, 0.0, 0.0);
    // A percentage needs the box size, so such a list stays as written.
    if ops
        .iter()
        .any(|op| matches!(op, TransformOp::Perspective(_) | TransformOp::Matrix3D(_)))
        && matrix == compose_4d_matrix(ops, 1.0, 1.0)
    {
        let two_d = [2, 3, 6, 7, 8, 9, 11, 14].iter().all(|&i| matrix[i] == 0.0);
        let mut out = String::new();
        if two_d {
            let values = [
                matrix[0], matrix[1], matrix[4], matrix[5], matrix[12], matrix[13],
            ];
            push_fn_vals(&mut out, "matrix", &values, "");
        } else {
            push_fn_vals(&mut out, "matrix3d", &matrix, "");
        }
        return out;
    }
    let mut out = String::new();
    for (index, op) in ops.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        write_transform_op(op, &mut out);
    }
    out
}

fn transform_length_is_zero(value: &TransformLength) -> bool {
    match value {
        TransformLength::Lp(lp) => is_zero_len(*lp) && !matches!(lp, LengthPct::Pct(_)),
        TransformLength::Expr(_) => false,
    }
}

fn write_transform_length(value: &TransformLength, out: &mut String) {
    match value {
        TransformLength::Lp(lp) => write_lp(*lp, out),
        TransformLength::Expr(node) => write_calc_node(node, out),
    }
}

fn push_length_pair(
    out: &mut String,
    name: &str,
    x: &TransformLength,
    y: Option<&TransformLength>,
) {
    out.push_str(name);
    out.push('(');
    write_transform_length(x, out);
    if let Some(y) = y {
        out.push_str(", ");
        write_transform_length(y, out);
    }
    out.push(')');
}

fn write_transform_op(op: &TransformOp, out: &mut String) {
    match op {
        TransformOp::Translate(x, y) => {
            let y = (!transform_length_is_zero(y)).then_some(y);
            push_length_pair(out, "translate", x, y);
        }
        TransformOp::TranslateX(x) => push_length_pair(out, "translateX", x, None),
        TransformOp::TranslateY(y) => push_length_pair(out, "translateY", y, None),
        TransformOp::TranslateZ(z) => push_fn_vals(out, "translateZ", &[*z], "px"),
        TransformOp::Translate3D(x, y, z) => {
            out.push_str("translate3d(");
            write_transform_length(x, out);
            out.push_str(", ");
            write_transform_length(y, out);
            out.push_str(", ");
            push_num(out, *z);
            out.push_str("px)");
        }
        TransformOp::Scale(x, y) => {
            if x == y {
                push_fn_vals(out, "scale", &[*x], "");
            } else {
                push_fn_vals(out, "scale", &[*x, *y], "");
            }
        }
        TransformOp::ScaleX(x) => push_fn_vals(out, "scaleX", &[*x], ""),
        TransformOp::ScaleY(y) => push_fn_vals(out, "scaleY", &[*y], ""),
        TransformOp::ScaleZ(z) => push_fn_vals(out, "scaleZ", &[*z], ""),
        TransformOp::Scale3D(x, y, z) => push_fn_vals(out, "scale3d", &[*x, *y, *z], ""),
        TransformOp::Rotate(deg) => push_fn_vals(out, "rotate", &[*deg], "deg"),
        TransformOp::RotateX(deg) => push_fn_vals(out, "rotateX", &[*deg], "deg"),
        TransformOp::RotateY(deg) => push_fn_vals(out, "rotateY", &[*deg], "deg"),
        TransformOp::RotateZ(deg) => push_fn_vals(out, "rotateZ", &[*deg], "deg"),
        TransformOp::Rotate3D(x, y, z, deg) => {
            push_fn_vals(out, "rotate3d", &[*x, *y, *z, *deg], "deg")
        }
        TransformOp::Skew(x, y) => {
            if *y == 0.0 {
                push_fn_vals(out, "skew", &[*x], "deg");
            } else {
                out.push_str("skew(");
                push_num(out, *x);
                out.push_str("deg, ");
                push_num(out, *y);
                out.push_str("deg)");
            }
        }
        TransformOp::SkewX(deg) => push_fn_vals(out, "skewX", &[*deg], "deg"),
        TransformOp::SkewY(deg) => push_fn_vals(out, "skewY", &[*deg], "deg"),
        TransformOp::Matrix(m) => push_fn_vals(out, "matrix", m, ""),
        TransformOp::Matrix3D(m) => push_fn_vals(out, "matrix3d", m, ""),
        TransformOp::Perspective(distance) => {
            if distance.is_finite() {
                push_fn_vals(out, "perspective", &[*distance], "px");
            } else {
                out.push_str("perspective(none)");
            }
        }
    }
}

fn push_num(out: &mut String, value: f32) {
    push_f32_css(out, canon_f32(value));
}

fn push_fn_vals(out: &mut String, name: &str, values: &[f32], suffix: &str) {
    out.push_str(name);
    out.push('(');
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        push_num(out, *value);
    }
    out.push_str(suffix);
    out.push(')');
}

pub fn write_box_shadows(shadows: &[BoxShadow], current: ColorRef, pool: &StylePool) -> String {
    if shadows.is_empty() {
        return "none".to_owned();
    }
    let mut out = String::new();
    for (index, shadow) in shadows.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        let color = if shadow.color.is_current() {
            current
        } else {
            shadow.color
        };
        pool.write_color(color, &mut out);
        for value in [shadow.offset_x, shadow.offset_y, shadow.blur, shadow.spread] {
            out.push(' ');
            push_num(&mut out, value);
            out.push_str("px");
        }
        if shadow.inset {
            out.push_str(" inset");
        }
    }
    out
}

pub fn write_text_shadows(shadows: &[TextShadow], current: ColorRef, pool: &StylePool) -> String {
    if shadows.is_empty() {
        return "none".to_owned();
    }
    let mut out = String::new();
    for (index, shadow) in shadows.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        let color = if shadow.color.is_current() {
            current
        } else {
            shadow.color
        };
        pool.write_color(color, &mut out);
        for value in [shadow.offset_x, shadow.offset_y, shadow.blur] {
            out.push(' ');
            push_num(&mut out, value);
            out.push_str("px");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computed::Rgba8;

    fn pool() -> StylePool {
        StylePool::new()
    }

    fn ctx() -> EvalContext {
        EvalContext::default()
    }

    fn limits() -> StyleLimits {
        StyleLimits::default()
    }

    #[test]
    fn parses_multiple_box_shadows() {
        let input = "1px 2px 3px 4px red, inset 0 0 5px rgba(0, 0, 0, 0.5)";
        let shadows = parse_box_shadows(input, &ctx(), false, &limits(), &mut pool()).unwrap();
        assert_eq!(shadows.len(), 2);
        assert_eq!(shadows[0].offset_x, 1.0);
        assert_eq!(shadows[0].spread, 4.0);
        assert_eq!(
            shadows[0].color,
            ColorRef::from_rgba8(Rgba8::rgba(255, 0, 0, 255))
        );
        assert!(!shadows[0].inset);
        assert!(shadows[1].inset);
        assert_eq!(shadows[1].blur, 5.0);
    }

    #[test]
    fn accepts_inset_before_or_after_lengths() {
        let shadows =
            parse_box_shadows("red 1px 2px inset", &ctx(), false, &limits(), &mut pool()).unwrap();
        assert_eq!(shadows.len(), 1);
        assert!(shadows[0].inset);
        let shadows = parse_box_shadows(
            "inset red 1px 2px 3px",
            &ctx(),
            false,
            &limits(),
            &mut pool(),
        )
        .unwrap();
        assert!(shadows[0].inset);
        assert_eq!(shadows[0].blur, 3.0);
    }

    #[test]
    fn rejects_repeated_or_misordered_shadow_parts() {
        for input in [
            "red 1px 2px blue",
            "-4px red 4px",
            "-4px 4px inset inset",
            "inset 1px 1px inset",
            "4px red inset -4px",
            "4px -4px red 0",
            "red -4px 4px green",
        ] {
            assert!(
                parse_box_shadows(input, &ctx(), false, &limits(), &mut pool()).is_none(),
                "{input}"
            );
        }
        assert!(
            parse_text_shadows("red 10px 20px blue", &ctx(), false, &limits(), &mut pool())
                .is_none()
        );
    }

    #[test]
    fn rejects_negative_blur_and_clamps_calc_blur() {
        assert!(parse_box_shadows("0 0 -1px red", &ctx(), false, &limits(), &mut pool()).is_none());
        assert!(
            parse_text_shadows("0 0 -2px red", &ctx(), false, &limits(), &mut pool()).is_none()
        );
        let shadow =
            parse_box_shadows("1px 1px calc(-1px)", &ctx(), false, &limits(), &mut pool()).unwrap();
        assert_eq!(shadow[0].blur, 0.0);
        let mut context = ctx();
        context.font_size = 40.0;
        let text = parse_text_shadows(
            "calc(-0.5em + 10px) calc(-0.5em + 10px) calc(-0.5em + 10px)",
            &context,
            false,
            &limits(),
            &mut pool(),
        )
        .unwrap();
        assert_eq!(
            (text[0].offset_x, text[0].offset_y, text[0].blur),
            (-10.0, -10.0, 0.0)
        );
    }

    #[test]
    fn parses_3d_and_calc_transforms() {
        let ops = parse_transform_list(
            "scale3d(50%, 250%, 300%) scaleZ(25%) matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1) translate(1px, 0%) rotate3d(1, 0, 0, calc(45deg)) translate3d(1px, 2px, 3px) skew(calc(45deg), 0) perspective(none)",
            &ctx(),
            &limits(),
        )
        .unwrap();
        assert_eq!(ops[0], TransformOp::Scale3D(0.5, 2.5, 3.0));
        assert_eq!(ops[1], TransformOp::ScaleZ(0.25));
        assert!(matches!(ops[2], TransformOp::Matrix3D(_)));
        assert_eq!(
            ops[3],
            TransformOp::Translate(
                TransformLength::Lp(LengthPct::Px(1.0)),
                TransformLength::Lp(LengthPct::Pct(0.0))
            )
        );
        assert_eq!(ops[4], TransformOp::Rotate3D(1.0, 0.0, 0.0, 45.0));
        assert_eq!(
            ops[5],
            TransformOp::Translate3D(
                TransformLength::Lp(LengthPct::Px(1.0)),
                TransformLength::Lp(LengthPct::Px(2.0)),
                3.0
            )
        );
        assert_eq!(ops[6], TransformOp::Skew(45.0, 0.0));
        assert_eq!(ops[7], TransformOp::Perspective(f32::INFINITY));
        assert_eq!(
            write_transform(&ops[..2]),
            "scale3d(0.5, 2.5, 3) scaleZ(0.25)"
        );
        assert_eq!(write_transform(&ops[3..4]), "translate(1px, 0%)");
        assert_eq!(write_transform(&ops[7..8]), "matrix(1, 0, 0, 1, 0, 0)");
        let perspective = parse_transform_list("perspective(10px)", &ctx(), &limits()).unwrap();
        assert_eq!(
            write_transform(&perspective),
            "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.1, 0, 0, 0, 1)"
        );
        let combined =
            parse_transform_list("translate(10px) perspective(10px)", &ctx(), &limits()).unwrap();
        assert_eq!(
            write_transform(&combined),
            "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, -1, 0, 1, -0.1, 10, 0, 0, 1)"
        );
        for (input, expected) in [
            (
                "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 3, 4, 0, 1)",
                "matrix(1, 0, 0, 1, 3, 4)",
            ),
            (
                "translateX(10%) perspective(10px)",
                "translateX(10%) perspective(10px)",
            ),
        ] {
            let ops = parse_transform_list(input, &ctx(), &limits()).unwrap();
            assert_eq!(write_transform(&ops), expected, "{input}");
        }
        let mixed = parse_transform_list("translateX(min(100%, 20px))", &ctx(), &limits()).unwrap();
        assert_eq!(write_transform(&mixed), "translateX(min(100%, 20px))");
        assert_eq!(
            compose_2d_matrix(&mixed, 200.0, 100.0),
            [1.0, 0.0, 0.0, 1.0, 20.0, 0.0]
        );
    }

    #[test]
    fn skew_two_args_serializes_both_units_and_reparses() {
        let ops = parse_transform_list("skew(10deg, 20deg)", &ctx(), &limits()).unwrap();
        let serialized = write_transform(&ops);
        assert_eq!(serialized, "skew(10deg, 20deg)");
        assert_eq!(
            parse_transform_list(&serialized, &ctx(), &limits()),
            Some(ops)
        );
    }

    #[test]
    fn writes_box_and_text_shadows_like_stylo() {
        let shadow = parse_box_shadows("1px 2px", &ctx(), false, &limits(), &mut pool()).unwrap();
        assert_eq!(
            write_box_shadows(
                &shadow,
                ColorRef::from_rgba8(Rgba8::rgba(0, 0, 255, 255)),
                &pool()
            ),
            "rgb(0, 0, 255) 1px 2px 0px 0px"
        );
        let text = parse_text_shadows("red 10px 20px 30px", &ctx(), false, &limits(), &mut pool())
            .unwrap();
        assert_eq!(
            write_text_shadows(&text, ColorRef::BLACK, &pool()),
            "rgb(255, 0, 0) 10px 20px 30px"
        );
    }

    #[test]
    fn compose_2d_matrix_stays_finite_on_extreme_scales() {
        let ops =
            parse_transform_list("scale(1e25) scale(1e25) scale(0)", &ctx(), &limits()).unwrap();
        let matrix = compose_2d_matrix(&ops, 100.0, 100.0);
        assert!(matrix.iter().all(|v| v.is_finite()), "{matrix:?}");
        let ok = parse_transform_list("scale(2)", &ctx(), &limits()).unwrap();
        assert_eq!(
            compose_2d_matrix(&ok, 100.0, 100.0),
            [2.0, 0.0, 0.0, 2.0, 0.0, 0.0]
        );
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

    #[test]
    fn splits_transform_args_with_nested_and_unbalanced_parens() {
        let ops = parse_transform_list(
            "matrix(1, 2, 3, 4, 5, calc(6)) rotate3d(1, 0, 0, calc(45deg))",
            &ctx(),
            &limits(),
        )
        .unwrap();
        assert_eq!(ops[0], TransformOp::Matrix([1.0, 2.0, 3.0, 4.0, 5.0, 6.0]));
        assert_eq!(ops[1], TransformOp::Rotate3D(1.0, 0.0, 0.0, 45.0));
        for input in [
            "matrix(1, 2, 3, 4, 5, 6,)",
            "matrix(1, 2, 3, 4, 5)",
            "matrix(1, 2, 3, 4, 5, 6))",
            "matrix(calc(1, 2, 3, 4, 5, 6",
            "matrix(1, 2, 3, 4, 5, 6",
        ] {
            assert!(
                parse_transform_list(input, &ctx(), &limits()).is_none(),
                "{input}"
            );
        }
    }

    #[test]
    fn shadow_and_transform_lists_keep_items_above_the_old_cap() {
        let count = 16_385;
        let shadows = vec!["0 0"; count].join(",");
        assert_eq!(
            parse_box_shadows(&shadows, &ctx(), false, &limits(), &mut StylePool::new())
                .map(|v| v.len()),
            Some(count)
        );
        let transforms = vec!["scale(1)"; count].join(" ");
        assert_eq!(
            parse_transform_list(&transforms, &ctx(), &limits()).map(|v| v.len()),
            Some(count)
        );
    }
}
