// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Transform, filter and box-shadow longhands.

use super::syntax::{parse_part, ComponentKind, ExtCtx, Input, Syntax};
use super::value::{ExtValue, Sep};
use super::ExtRow;
use crate::computed::types::LengthPct;
use crate::computed::StylePool;
use crate::properties::PropertyId;
use crate::syntax::tokenizer::unescape_css;
use crate::values::calc::CalcNode;

/// One row of this family's table.
const fn row(id: PropertyId, initial: &'static str, syntax: &'static Syntax) -> ExtRow {
    ExtRow {
        id,
        initial,
        syntax,
    }
}

pub static ROWS: &[ExtRow] = &[
    row(PropertyId::Perspective, "none", &PERSPECTIVE),
    row(PropertyId::PerspectiveOrigin, "50% 50%", &POSITION),
    row(PropertyId::Rotate, "none", &ROTATE),
    row(PropertyId::Scale, "none", &SCALE),
    row(PropertyId::Translate, "none", &TRANSLATE),
    row(
        PropertyId::TransformOrigin,
        "50% 50% 0px",
        &TRANSFORM_ORIGIN,
    ),
    row(PropertyId::Zoom, "1", &ZOOM),
    row(
        PropertyId::ImageOrientation,
        "from-image",
        &IMAGE_ORIENTATION,
    ),
    row(PropertyId::BackdropFilter, "none", &BACKDROP_FILTER),
    row(PropertyId::BoxShadowBlur, "0px", &BOX_SHADOW_BLUR),
    row(
        PropertyId::BoxShadowColor,
        "currentcolor",
        &BOX_SHADOW_COLOR,
    ),
    row(PropertyId::BoxShadowOffset, "none", &BOX_SHADOW_OFFSET),
    row(
        PropertyId::BoxShadowPosition,
        "outset",
        &BOX_SHADOW_POSITION,
    ),
    row(PropertyId::BoxShadowSpread, "0px", &BOX_SHADOW_SPREAD),
];

static NONE: Syntax = Syntax::Keywords(&["none"]);
static NORMAL: Syntax = Syntax::Keywords(&["normal"]);
static CENTER: Syntax = Syntax::Keywords(&["center"]);
static HORIZONTAL_SIDE: Syntax = Syntax::Keywords(&["left", "right"]);
static VERTICAL_SIDE: Syntax = Syntax::Keywords(&["top", "bottom"]);
static AXIS: Syntax = Syntax::Keywords(&["x", "y", "z"]);
static IMAGE_ORIENTATION: Syntax = Syntax::Keywords(&["from-image", "none"]);
static SHADOW_POSITION: Syntax = Syntax::Keywords(&["inset", "outset"]);
static LENGTH_ANY: Syntax = Syntax::Length {
    min: f32::NEG_INFINITY,
};
static LENGTH_NON_NEGATIVE: Syntax = Syntax::Length { min: 0.0 };
static LENGTH_PCT_ANY: Syntax = Syntax::LengthPct {
    min: f32::NEG_INFINITY,
};
static PERCENT_ANY: Syntax = Syntax::Percent {
    min: f32::NEG_INFINITY,
};
static PERCENT_NON_NEGATIVE: Syntax = Syntax::Percent { min: 0.0 };
static NUMBER_ANY: Syntax = Syntax::Number {
    min: f32::MIN,
    max: f32::MAX,
};
static NUMBER_NON_NEGATIVE: Syntax = Syntax::Number {
    min: 0.0,
    max: f32::MAX,
};
static ANGLE: Syntax = Syntax::Angle;
static COLOR: Syntax = Syntax::Color;
static URL: Syntax = Syntax::Url;

/// A comma-separated list of at least one item.
const fn comma_list(item: &'static Syntax) -> Syntax {
    Syntax::Repeat {
        item,
        sep: Sep::Comma,
        min: 1,
        max: usize::MAX,
    }
}

static PERSPECTIVE: Syntax = Syntax::OneOf(&[NONE, LENGTH_NON_NEGATIVE]);
static POSITION: Syntax = Syntax::Custom(parse_position_value);
static ROTATE: Syntax = Syntax::Custom(parse_rotate_value);
static SCALE: Syntax = Syntax::Custom(parse_scale_value);
static TRANSLATE: Syntax = Syntax::Custom(parse_translate_value);
static TRANSFORM_ORIGIN: Syntax = Syntax::Custom(parse_transform_origin_value);
static ZOOM_INPUT: Syntax = Syntax::OneOf(&[NORMAL, PERCENT_NON_NEGATIVE, NUMBER_NON_NEGATIVE]);
static ZOOM: Syntax = Syntax::Map(&ZOOM_INPUT, zoom_number);
static BACKDROP_FILTER: Syntax = Syntax::Custom(parse_filter_list);
static OFFSET_ITEM: Syntax = Syntax::Custom(parse_box_shadow_offset);
static BOX_SHADOW_OFFSET: Syntax = comma_list(&OFFSET_ITEM);
static BOX_SHADOW_BLUR: Syntax = comma_list(&LENGTH_NON_NEGATIVE);
static BOX_SHADOW_COLOR: Syntax = comma_list(&COLOR);
static BOX_SHADOW_POSITION: Syntax = comma_list(&SHADOW_POSITION);
static BOX_SHADOW_SPREAD: Syntax = comma_list(&LENGTH_ANY);

/// Parse one syntax node, leaving the cursor untouched when it does not match.
fn try_part(
    syntax: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mark = input.save();
    let value = parse_part(syntax, input, pool, ctx);
    if value.is_none() {
        input.restore(mark);
    }
    value
}

/// Read one `<length>` as computed pixels.
fn next_px(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<f32> {
    match try_part(&LENGTH_ANY, input, pool, ctx)? {
        ExtValue::Px(px) => Some(px),
        _ => None,
    }
}

/// Read an optional `<length>` as computed pixels, zero when absent.
fn next_depth(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> f32 {
    next_px(input, pool, ctx).unwrap_or(0.0)
}

/// Read one `<length-percentage>` as a computed length percentage.
fn next_length_pct(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<LengthPct> {
    match try_part(&LENGTH_PCT_ANY, input, pool, ctx)? {
        ExtValue::LengthPct(value) => Some(value),
        _ => None,
    }
}

/// Read one `<number>`.
fn next_number(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<f32> {
    match try_part(&NUMBER_ANY, input, pool, ctx)? {
        ExtValue::Number(number) => Some(number),
        _ => None,
    }
}

/// Read one `<angle>` in degrees.
fn next_angle(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<f32> {
    match try_part(&ANGLE, input, pool, ctx)? {
        ExtValue::Angle(degrees) => Some(degrees),
        _ => None,
    }
}

/// `<number> | <percentage>` as a number; percentages divide by 100 (ScaleFactor).
fn next_scale_factor(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<f32> {
    if let Some(ExtValue::Number(number)) = try_part(&NUMBER_ANY, input, pool, ctx) {
        return Some(number);
    }
    match try_part(&PERCENT_ANY, input, pool, ctx) {
        Some(ExtValue::Percent(percent)) => Some(percent / 100.0),
        _ => None,
    }
}

/// A space-separated value list, as Stylo writes most space-separated values.
fn list(items: Vec<ExtValue>) -> ExtValue {
    ExtValue::List {
        sep: Sep::Space,
        items: items.into_boxed_slice(),
    }
}

/// `zoom` computes to a number; `normal` and zero are 1 (computed/box.rs Zoom).
fn zoom_number(value: ExtValue) -> Option<ExtValue> {
    let number = match value {
        ExtValue::Keyword("normal") => 1.0,
        ExtValue::Percent(percent) => percent / 100.0,
        ExtValue::Number(number) => number,
        _ => return None,
    };
    Some(ExtValue::Number(if number == 0.0 { 1.0 } else { number }))
}

/// A `calc()` of a pixel and a percentage part.
const fn calc_lp(px: f32, pct: f32) -> LengthPct {
    LengthPct::Calc { px, pct }
}

/// `LengthPercentage::hundred_percent_minus`: `calc(100% - value)`.
fn hundred_percent_minus(pool: &mut StylePool, value: LengthPct) -> LengthPct {
    match value {
        LengthPct::Px(px) => calc_lp(-px, 100.0),
        LengthPct::Pct(pct) => LengthPct::Pct(100.0 - pct),
        LengthPct::Calc { px, pct } => {
            let (px, pct) = (-px, 100.0 - pct);
            if pct == 0.0 {
                LengthPct::Px(px)
            } else if px == 0.0 {
                LengthPct::Pct(pct)
            } else {
                calc_lp(px, pct)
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

#[derive(Clone, Copy)]
enum Side {
    Start,
    End,
}

/// The side keyword syntax of one axis.
fn side_syntax(horizontal: bool) -> &'static Syntax {
    if horizontal {
        &HORIZONTAL_SIDE
    } else {
        &VERTICAL_SIDE
    }
}

/// `left`/`top` are start sides, `right`/`bottom` end sides.
fn side_of(keyword: &str) -> Side {
    if keyword == "left" || keyword == "top" {
        Side::Start
    } else {
        Side::End
    }
}

#[derive(Clone, Copy)]
enum PosComponent {
    Center,
    Length(LengthPct),
    Side(Side, Option<LengthPct>),
}

/// `PositionComponent::parse_quirky` (values/specified/position.rs).
fn parse_position_component(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    horizontal: bool,
) -> Option<PosComponent> {
    if try_part(&CENTER, input, pool, ctx).is_some() {
        return Some(PosComponent::Center);
    }
    if let Some(value) = next_length_pct(input, pool, ctx) {
        return Some(PosComponent::Length(value));
    }
    let ExtValue::Keyword(word) = try_part(side_syntax(horizontal), input, pool, ctx)? else {
        return None;
    };
    let offset = next_length_pct(input, pool, ctx);
    Some(PosComponent::Side(side_of(word), offset))
}

/// `Position::parse_three_value_quirky` with quirks off (values/specified/position.rs).
fn parse_position_pair(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(PosComponent, PosComponent)> {
    match parse_position_component(input, pool, ctx, true) {
        Some(PosComponent::Center) => {
            if let Some(y) = parse_position_component(input, pool, ctx, false) {
                return Some((PosComponent::Center, y));
            }
            let x =
                parse_position_component(input, pool, ctx, true).unwrap_or(PosComponent::Center);
            return Some((x, PosComponent::Center));
        }
        Some(PosComponent::Side(side, offset)) => {
            if try_part(&CENTER, input, pool, ctx).is_some() {
                return Some((PosComponent::Side(side, offset), PosComponent::Center));
            }
            if let Some(ExtValue::Keyword(word)) = try_part(&VERTICAL_SIDE, input, pool, ctx) {
                let y_offset = next_length_pct(input, pool, ctx);
                let y = PosComponent::Side(side_of(word), y_offset);
                return Some((PosComponent::Side(side, offset), y));
            }
            let y = match offset {
                Some(value) => PosComponent::Length(value),
                None => PosComponent::Center,
            };
            return Some((PosComponent::Side(side, None), y));
        }
        Some(PosComponent::Length(value)) => {
            if let Some(ExtValue::Keyword(word)) = try_part(&VERTICAL_SIDE, input, pool, ctx) {
                return Some((
                    PosComponent::Length(value),
                    PosComponent::Side(side_of(word), None),
                ));
            }
            if let Some(y) = next_length_pct(input, pool, ctx) {
                return Some((PosComponent::Length(value), PosComponent::Length(y)));
            }
            let _ = try_part(&CENTER, input, pool, ctx);
            return Some((PosComponent::Length(value), PosComponent::Center));
        }
        None => {}
    }
    let ExtValue::Keyword(word) = try_part(&VERTICAL_SIDE, input, pool, ctx)? else {
        return None;
    };
    let y_side = side_of(word);
    let mark = input.save();
    let y_offset = next_length_pct(input, pool, ctx);
    if let Some(ExtValue::Keyword(word)) = try_part(&HORIZONTAL_SIDE, input, pool, ctx) {
        let x_offset = next_length_pct(input, pool, ctx);
        let x = PosComponent::Side(side_of(word), x_offset);
        return Some((x, PosComponent::Side(y_side, y_offset)));
    }
    if try_part(&CENTER, input, pool, ctx).is_some() {
        return Some((PosComponent::Center, PosComponent::Side(y_side, y_offset)));
    }
    input.restore(mark);
    Some((PosComponent::Center, PosComponent::Side(y_side, None)))
}

/// `PositionComponent::to_computed_value` (values/specified/position.rs).
fn computed_position_component(pool: &mut StylePool, component: PosComponent) -> LengthPct {
    match component {
        PosComponent::Center => LengthPct::Pct(50.0),
        PosComponent::Length(value) => value,
        PosComponent::Side(Side::Start, None) => LengthPct::Pct(0.0),
        PosComponent::Side(Side::End, None) => LengthPct::Pct(100.0),
        PosComponent::Side(Side::Start, Some(value)) => value,
        PosComponent::Side(Side::End, Some(value)) => hundred_percent_minus(pool, value),
    }
}

/// `perspective-origin`: the computed positions, after the three-value part check.
fn parse_position_value(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let (x, y) = parse_position_pair(input, pool, ctx)?;
    let has_offset = |component: PosComponent| matches!(component, PosComponent::Side(_, Some(_)));
    if has_offset(x) != has_offset(y) {
        return None;
    }
    let x = computed_position_component(pool, x);
    let y = computed_position_component(pool, y);
    Some(list(vec![ExtValue::LengthPct(x), ExtValue::LengthPct(y)]))
}

#[derive(Clone, Copy)]
enum OriginComponent {
    Center,
    Side(Side),
    Length(LengthPct),
}

/// `OriginComponent::parse` (values/generics/transform.rs): no offset after the keyword.
fn parse_origin_component(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    horizontal: bool,
) -> Option<OriginComponent> {
    if try_part(&CENTER, input, pool, ctx).is_some() {
        return Some(OriginComponent::Center);
    }
    if let Some(value) = next_length_pct(input, pool, ctx) {
        return Some(OriginComponent::Length(value));
    }
    let ExtValue::Keyword(word) = try_part(side_syntax(horizontal), input, pool, ctx)? else {
        return None;
    };
    Some(OriginComponent::Side(side_of(word)))
}

/// `TransformOrigin::parse`: two components and an optional depth.
fn parse_origin_triple(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(OriginComponent, OriginComponent, f32)> {
    match parse_origin_component(input, pool, ctx, true) {
        Some(OriginComponent::Center) => {
            if let Some(y) = parse_origin_component(input, pool, ctx, false) {
                return Some((OriginComponent::Center, y, next_depth(input, pool, ctx)));
            }
            if let Some(ExtValue::Keyword(word)) = try_part(&HORIZONTAL_SIDE, input, pool, ctx) {
                let depth = next_depth(input, pool, ctx);
                let x = OriginComponent::Side(side_of(word));
                return Some((x, OriginComponent::Center, depth));
            }
            return Some((OriginComponent::Center, OriginComponent::Center, 0.0));
        }
        Some(x) => {
            if let Some(y) = parse_origin_component(input, pool, ctx, false) {
                return Some((x, y, next_depth(input, pool, ctx)));
            }
            return Some((x, OriginComponent::Center, 0.0));
        }
        None => {}
    }
    let ExtValue::Keyword(word) = try_part(&VERTICAL_SIDE, input, pool, ctx)? else {
        return None;
    };
    let y = OriginComponent::Side(side_of(word));
    if let Some(ExtValue::Keyword(word)) = try_part(&HORIZONTAL_SIDE, input, pool, ctx) {
        let x = OriginComponent::Side(side_of(word));
        return Some((x, y, next_depth(input, pool, ctx)));
    }
    if try_part(&CENTER, input, pool, ctx).is_some() {
        return Some((OriginComponent::Center, y, next_depth(input, pool, ctx)));
    }
    Some((OriginComponent::Center, y, 0.0))
}

/// `OriginComponent::to_computed_value` (values/specified/transform.rs).
fn computed_origin_component(component: OriginComponent) -> LengthPct {
    match component {
        OriginComponent::Center => LengthPct::Pct(50.0),
        OriginComponent::Side(Side::Start) => LengthPct::Pct(0.0),
        OriginComponent::Side(Side::End) => LengthPct::Pct(100.0),
        OriginComponent::Length(value) => value,
    }
}

/// `transform-origin`: horizontal, vertical, then the depth in pixels.
fn parse_transform_origin_value(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let (x, y, depth) = parse_origin_triple(input, pool, ctx)?;
    let x = computed_origin_component(x);
    let y = computed_origin_component(y);
    Some(list(vec![
        ExtValue::LengthPct(x),
        ExtValue::LengthPct(y),
        ExtValue::Px(depth),
    ]))
}

#[derive(Clone, Copy)]
enum Axis {
    X,
    Y,
    Z,
}

/// `IsParallelTo`: the cross product with the axis is zero within euclid's 1e-6.
fn parallel(x: f32, y: f32, z: f32, axis: Axis) -> bool {
    let square = match axis {
        Axis::X => y * y + z * z,
        Axis::Y => x * x + z * z,
        Axis::Z => x * x + y * y,
    };
    square <= 1e-6
}

/// `Rotate::to_css`: axis keywords, a plain angle for the z axis, else three numbers.
fn rotate_3d(x: f32, y: f32, z: f32, angle: f32) -> ExtValue {
    if x == 0.0 && y == 0.0 && z == 0.0 {
        return list(vec![
            ExtValue::Number(x),
            ExtValue::Number(y),
            ExtValue::Number(z),
            ExtValue::Angle(angle),
        ]);
    }
    let keyword_angle = |sign: f32| if sign < 0.0 { -angle } else { angle };
    if parallel(x, y, z, Axis::X) {
        return list(vec![
            ExtValue::Keyword("x"),
            ExtValue::Angle(keyword_angle(x)),
        ]);
    }
    if parallel(x, y, z, Axis::Y) {
        return list(vec![
            ExtValue::Keyword("y"),
            ExtValue::Angle(keyword_angle(y)),
        ]);
    }
    if parallel(x, y, z, Axis::Z) {
        return ExtValue::Angle(keyword_angle(z));
    }
    list(vec![
        ExtValue::Number(x),
        ExtValue::Number(y),
        ExtValue::Number(z),
        ExtValue::Angle(angle),
    ])
}

/// The axis of `rotate`, either a keyword or three numbers.
fn parse_rotate_axis(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(f32, f32, f32)> {
    let mark = input.save();
    if let Some(ExtValue::Keyword(word)) = try_part(&AXIS, input, pool, ctx) {
        let axis = match word {
            "x" => (1.0, 0.0, 0.0),
            "y" => (0.0, 1.0, 0.0),
            _ => (0.0, 0.0, 1.0),
        };
        return Some(axis);
    }
    let x = next_number(input, pool, ctx);
    let y = next_number(input, pool, ctx);
    let z = next_number(input, pool, ctx);
    match (x, y, z) {
        (Some(x), Some(y), Some(z)) => Some((x, y, z)),
        _ => {
            input.restore(mark);
            None
        }
    }
}

/// `Rotate::parse`: `none`, `<angle>`, or an axis and an angle in either order.
fn parse_rotate_value(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if try_part(&NONE, input, pool, ctx).is_some() {
        return Some(ExtValue::Keyword("none"));
    }
    let angle = next_angle(input, pool, ctx);
    let axis = parse_rotate_axis(input, pool, ctx);
    let angle = angle.or_else(|| next_angle(input, pool, ctx))?;
    let Some((x, y, z)) = axis else {
        return Some(ExtValue::Angle(angle));
    };
    Some(rotate_3d(x, y, z, angle))
}

/// `Scale::parse` and its serialization (values/generics/transform.rs).
fn parse_scale_value(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if try_part(&NONE, input, pool, ctx).is_some() {
        return Some(ExtValue::Keyword("none"));
    }
    let x = next_scale_factor(input, pool, ctx)?;
    let (y, z) = match next_scale_factor(input, pool, ctx) {
        Some(y) => (y, next_scale_factor(input, pool, ctx).unwrap_or(1.0)),
        None => (x, 1.0),
    };
    let mut items = vec![ExtValue::Number(x)];
    if z != 1.0 || x != y {
        items.push(ExtValue::Number(y));
    }
    if z != 1.0 {
        items.push(ExtValue::Number(z));
    }
    Some(list(items))
}

/// `Translate::parse` and its serialization (values/generics/transform.rs).
fn parse_translate_value(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if try_part(&NONE, input, pool, ctx).is_some() {
        return Some(ExtValue::Keyword("none"));
    }
    let tx = next_length_pct(input, pool, ctx)?;
    let ty = next_length_pct(input, pool, ctx);
    let tz = match ty {
        Some(_) => next_px(input, pool, ctx).unwrap_or(0.0),
        None => 0.0,
    };
    let ty = ty.unwrap_or(LengthPct::Px(0.0));
    let ty_is_zero = matches!(ty, LengthPct::Px(px) if px == 0.0);
    let mut items = vec![ExtValue::LengthPct(tx)];
    if !(ty_is_zero && tz == 0.0) {
        items.push(ExtValue::LengthPct(ty));
        if tz != 0.0 {
            items.push(ExtValue::Px(tz));
        }
    }
    Some(list(items))
}

/// Canonical filter function names (values/specified/effects.rs Filter::parse).
fn filter_name(name: &str) -> Option<&'static str> {
    const NAMES: &[&str] = &[
        "blur",
        "brightness",
        "contrast",
        "drop-shadow",
        "grayscale",
        "hue-rotate",
        "invert",
        "opacity",
        "saturate",
        "sepia",
    ];
    NAMES.iter().copied().find(|k| k.eq_ignore_ascii_case(name))
}

/// A filter factor: `NonNegativeFactor`, or `ZeroToOneFactor` when clamped.
fn filter_factor(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    clamp_one: bool,
) -> Option<ExtValue> {
    let number = match try_part(&NUMBER_NON_NEGATIVE, input, pool, ctx) {
        Some(ExtValue::Number(number)) => number,
        _ => match try_part(&PERCENT_NON_NEGATIVE, input, pool, ctx)? {
            ExtValue::Percent(percent) => percent / 100.0,
            _ => return None,
        },
    };
    let number = if clamp_one { number.min(1.0) } else { number };
    Some(ExtValue::Number(number))
}

/// `hue-rotate`'s angle, which also accepts a unitless zero (Angle::parse_with_unitless).
fn filter_angle(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let mark = input.save();
    if let Some(ExtValue::Number(number)) = try_part(&NUMBER_ANY, input, pool, ctx) {
        if number == 0.0 {
            return Some(ExtValue::Angle(0.0));
        }
    }
    input.restore(mark);
    try_part(&ANGLE, input, pool, ctx)
}

/// `drop-shadow(<color>? <length> <length> <length>?)` (SimpleShadow::parse).
fn drop_shadow(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let color = try_part(&COLOR, input, pool, ctx);
    let horizontal = try_part(&LENGTH_ANY, input, pool, ctx)?;
    let vertical = try_part(&LENGTH_ANY, input, pool, ctx)?;
    let blur = try_part(&LENGTH_NON_NEGATIVE, input, pool, ctx).unwrap_or(ExtValue::Px(0.0));
    let color = color.or_else(|| try_part(&COLOR, input, pool, ctx));
    let color = color.unwrap_or(ExtValue::Color(None));
    Some(list(vec![color, horizontal, vertical, blur]))
}

/// One filter function, or a `url()` reference (Filter::parse).
fn parse_filter(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    if let Some(url) = try_part(&URL, input, pool, ctx) {
        return Some(url);
    }
    let component = input.next_component()?;
    if component.kind() != ComponentKind::Function {
        return None;
    }
    let name = filter_name(&unescape_css(component.name()))?;
    let mut inner = input.enter(component)?;
    let args = match name {
        "blur" => {
            try_part(&LENGTH_NON_NEGATIVE, &mut inner, pool, ctx).unwrap_or(ExtValue::Px(0.0))
        }
        "brightness" | "contrast" | "saturate" => {
            filter_factor(&mut inner, pool, ctx, false).unwrap_or(ExtValue::Number(1.0))
        }
        "grayscale" | "invert" | "opacity" | "sepia" => {
            filter_factor(&mut inner, pool, ctx, true).unwrap_or(ExtValue::Number(1.0))
        }
        "hue-rotate" => filter_angle(&mut inner, pool, ctx).unwrap_or(ExtValue::Angle(0.0)),
        "drop-shadow" => drop_shadow(&mut inner, pool, ctx)?,
        _ => return None,
    };
    if inner.peek().is_some() {
        return None;
    }
    Some(ExtValue::Func {
        name,
        args: Box::new(args),
    })
}

/// `backdrop-filter`: `none`, or a space-separated list of filter functions.
fn parse_filter_list(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if try_part(&NONE, input, pool, ctx).is_some() {
        return Some(ExtValue::Keyword("none"));
    }
    let mut items = Vec::new();
    while input.peek().is_some() {
        items.push(parse_filter(input, pool, ctx)?);
    }
    (!items.is_empty()).then(|| list(items))
}

/// `BoxShadowOffset`: `none`, or a `Size2D<Length>` that drops an equal second value.
fn parse_box_shadow_offset(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if try_part(&NONE, input, pool, ctx).is_some() {
        return Some(ExtValue::Keyword("none"));
    }
    let width = next_px(input, pool, ctx)?;
    let height = next_px(input, pool, ctx).unwrap_or(width);
    let mut items = vec![ExtValue::Px(width)];
    if height != width {
        items.push(ExtValue::Px(height));
    }
    Some(list(items))
}

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::computed::StylePool;
    use crate::limits::StyleLimits;
    use crate::properties::ext::{parse, ExtCtx};
    use crate::properties::property_meta;
    use crate::values::calc::EvalContext;

    fn text(property: &str, input: &str) -> Option<String> {
        let row = ROWS
            .iter()
            .find(|row| property_meta(row.id).name == property)?;
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: crate::computed::WritingMode::HorizontalTb,
        };
        let mut pool = StylePool::new();
        let value = parse(row.syntax, input, &mut pool, &ctx)?;
        let mut out = String::new();
        value.write(&pool, &mut out);
        Some(out)
    }

    #[test]
    fn computed_values_match_stylo() {
        // Inputs and expected texts from /tmp/audit/fails/<property>.tsv, refused
        // values from the matching WPT *-invalid.html files.
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("perspective", "none", Some("none")),
            ("perspective", "10px", Some("10px")),
            ("perspective", "10em", Some("160px")),
            ("perspective", "calc(-10px)", Some("0px")),
            ("perspective", "80%", None),
            ("perspective", "-1px", None),
            ("perspective", "1000", None),
            ("perspective-origin", "center", Some("50% 50%")),
            ("perspective-origin", "10%", Some("10% 50%")),
            ("perspective-origin", "right 40%", Some("100% 40%")),
            (
                "perspective-origin",
                "right 30% top -60px",
                Some("70% -60px"),
            ),
            ("perspective-origin", "left 10px", Some("0% 10px")),
            ("perspective-origin", "bottom right", Some("100% 100%")),
            ("perspective-origin", "auto", None),
            ("perspective-origin", "1px 2px 3px", None),
            ("perspective-origin", "left right", None),
            ("perspective-origin", "left 4px top", None),
            ("rotate", "none", Some("none")),
            ("rotate", "0deg", Some("0deg")),
            ("rotate", "100 200 300 400grad", Some("100 200 300 360deg")),
            ("rotate", "400grad 100 200 300", Some("100 200 300 360deg")),
            ("rotate", "x 400grad", Some("x 360deg")),
            ("rotate", "-0.5 0 0 400grad", Some("x -360deg")),
            ("rotate", "0 0 -0.5 400grad", Some("-360deg")),
            ("rotate", "0 0 0 400grad", Some("0 0 0 360deg")),
            ("rotate", "100px", None),
            ("rotate", "100 200 400deg", None),
            ("rotate", "x y 45deg", None),
            ("rotate", "45deg x y", None),
            ("rotate", "1 2 3", None),
            ("scale", "none", Some("none")),
            ("scale", "1", Some("1")),
            ("scale", "1%", Some("0.01")),
            ("scale", "100% 200%", Some("1 2")),
            ("scale", "100 100 2", Some("100 100 2")),
            ("scale", "100 200 1", Some("100 200")),
            ("scale", "calc(200%)", Some("2")),
            ("scale", "-100 -100 1", Some("-100")),
            ("scale", "100px", None),
            ("scale", "100 200 300 400", None),
            ("scale", "1 junk", None),
            ("scale", "calc(100px)", None),
            ("translate", "none", Some("none")),
            ("translate", "0", Some("0px")),
            ("translate", "0px", Some("0px")),
            ("translate", "100%", Some("100%")),
            ("translate", "100px 0px", Some("100px")),
            ("translate", "100px 0%", Some("100px 0%")),
            ("translate", "100px 0px 300px", Some("100px 0px 300px")),
            ("translate", "100px 200px 0px", Some("100px 200px")),
            ("translate", "0em 0em 100px", Some("0px 0px 100px")),
            ("translate", "100deg", None),
            ("translate", "100px 200px 300%", None),
            ("translate", "100px junk", None),
            ("transform-origin", "10%", Some("10% 50% 0px")),
            ("transform-origin", "center left 6px", Some("0% 50% 6px")),
            ("transform-origin", "-1px bottom 5px", Some("-1px 100% 5px")),
            ("transform-origin", "calc(2em + 3ex)", Some("56px 50% 0px")),
            ("transform-origin", "-1px -2px -3px", Some("-1px -2px -3px")),
            ("transform-origin", "left center", Some("0% 50% 0px")),
            ("transform-origin", "1px 2px 3%", None),
            ("transform-origin", "top 1px", None),
            ("transform-origin", "1px left", None),
            ("transform-origin", "right left", None),
            ("zoom", "normal", Some("1")),
            ("zoom", "1.5", Some("1.5")),
            ("zoom", "150%", Some("1.5")),
            ("zoom", "0", Some("1")),
            ("zoom", "0%", Some("1")),
            ("zoom", "calc(100% - 50%)", Some("0.5")),
            ("zoom", "-1", None),
            ("zoom", "50px", None),
            ("zoom", "0.5 0.5", None),
            ("image-orientation", "from-image", Some("from-image")),
            ("image-orientation", "none", Some("none")),
            ("image-orientation", "NONE", Some("none")),
            ("image-orientation", "0deg", None),
            ("image-orientation", "flip", None),
            ("image-orientation", "auto", None),
            ("backdrop-filter", "none", Some("none")),
            ("backdrop-filter", "blur(100px)", Some("blur(100px)")),
            ("backdrop-filter", "blur()", Some("blur(0px)")),
            ("backdrop-filter", "blur(0)", Some("blur(0px)")),
            ("backdrop-filter", "brightness(300%)", Some("brightness(3)")),
            ("backdrop-filter", "brightness()", Some("brightness(1)")),
            ("backdrop-filter", "grayscale(50%)", Some("grayscale(0.5)")),
            ("backdrop-filter", "grayscale(200%)", Some("grayscale(1)")),
            (
                "backdrop-filter",
                "hue-rotate(0.5turn)",
                Some("hue-rotate(180deg)"),
            ),
            ("backdrop-filter", "hue-rotate(0)", Some("hue-rotate(0deg)")),
            ("backdrop-filter", "hue-rotate()", Some("hue-rotate(0deg)")),
            (
                "backdrop-filter",
                "drop-shadow(red 1px 2px 3px)",
                Some("drop-shadow(rgb(255, 0, 0) 1px 2px 3px)"),
            ),
            (
                "backdrop-filter",
                "drop-shadow(#abc 0 0 0)",
                Some("drop-shadow(rgb(170, 187, 204) 0px 0px 0px)"),
            ),
            ("backdrop-filter", "url('#a')", Some("url(\"#a\")")),
            (
                "backdrop-filter",
                "blur(2px) brightness(200%)",
                Some("blur(2px) brightness(2)"),
            ),
            (
                "backdrop-filter",
                "grayscale(50%) sepia(25%) saturate(75%) invert(20%)",
                Some("grayscale(0.5) sepia(0.25) saturate(0.75) invert(0.2)"),
            ),
            (
                "backdrop-filter",
                "opacity(90%) brightness(60%) contrast(30%)",
                Some("opacity(0.9) brightness(0.6) contrast(0.3)"),
            ),
            ("backdrop-filter", "blur(1px 1px)", None),
            ("backdrop-filter", "blur(10%)", None),
            ("backdrop-filter", "brightness(-20)", None),
            ("backdrop-filter", "grayscale(30px)", None),
            ("backdrop-filter", "hue-rotate(10)", None),
            ("backdrop-filter", "none blur(1px)", None),
            ("backdrop-filter", "drop-shadow(1px 2px -1px)", None),
            ("backdrop-filter", "drop-shadow(red 1px)", None),
            ("backdrop-filter", "unknown(1)", None),
            ("box-shadow-blur", "0px", Some("0px")),
            ("box-shadow-blur", "1px", Some("1px")),
            ("box-shadow-blur", "1em", Some("16px")),
            ("box-shadow-blur", "1px, 2px", Some("1px, 2px")),
            ("box-shadow-blur", "calc(1em + 2px)", Some("18px")),
            ("box-shadow-blur", "-1px", None),
            ("box-shadow-blur", "10%", None),
            ("box-shadow-blur", "none", None),
            ("box-shadow-blur", "1px,", None),
            ("box-shadow-color", "red", Some("rgb(255, 0, 0)")),
            ("box-shadow-color", "transparent", Some("rgba(0, 0, 0, 0)")),
            ("box-shadow-color", "#234", Some("rgb(34, 51, 68)")),
            ("box-shadow-color", "rgb(2, 3, 4)", Some("rgb(2, 3, 4)")),
            (
                "box-shadow-color",
                "rgba(2, 3, 4, 0.5)",
                Some("rgba(2, 3, 4, 0.5)"),
            ),
            (
                "box-shadow-color",
                "red, blue",
                Some("rgb(255, 0, 0), rgb(0, 0, 255)"),
            ),
            ("box-shadow-color", "auto", None),
            ("box-shadow-color", "123", None),
            ("box-shadow-color", "#12", None),
            ("box-shadow-offset", "none", Some("none")),
            ("box-shadow-offset", "0", Some("0px")),
            ("box-shadow-offset", "0 0", Some("0px")),
            ("box-shadow-offset", "10px 0", Some("10px 0px")),
            (
                "box-shadow-offset",
                "10px 20px, 30px 40px",
                Some("10px 20px, 30px 40px"),
            ),
            (
                "box-shadow-offset",
                "calc(1em + 1px) calc(-1em + 1px)",
                Some("17px -15px"),
            ),
            ("box-shadow-offset", "auto", None),
            ("box-shadow-offset", "1px 2px 3px", None),
            ("box-shadow-offset", "1px,", None),
            ("box-shadow-position", "inset", Some("inset")),
            ("box-shadow-position", "outset", Some("outset")),
            (
                "box-shadow-position",
                "inset, outset",
                Some("inset, outset"),
            ),
            (
                "box-shadow-position",
                "outset, inset",
                Some("outset, inset"),
            ),
            ("box-shadow-position", "none", None),
            ("box-shadow-position", "inset outset", None),
            ("box-shadow-position", "inset,", None),
            ("box-shadow-spread", "0px", Some("0px")),
            ("box-shadow-spread", "1em", Some("16px")),
            ("box-shadow-spread", "-1px", Some("-1px")),
            ("box-shadow-spread", "calc(1em + 2px)", Some("18px")),
            ("box-shadow-spread", "1px, 2px", Some("1px, 2px")),
            ("box-shadow-spread", "10%", None),
            ("box-shadow-spread", "none", None),
            ("box-shadow-spread", "1px,", None),
        ];
        for (property, input, expected) in cases {
            assert_eq!(
                text(property, input).as_deref(),
                *expected,
                "{property}: {input}"
            );
        }
    }
}
