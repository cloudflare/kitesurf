// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Transform, filter and box-shadow longhands.

use super::syntax::{
    comma_repeat, keyword_part, length_pct_part, parse_pos_pair, parse_pos_part, parse_side,
    position_value, rows, space_repeat, try_part, ComponentKind, ExtCtx, Input, PosPart, Syntax,
};
use super::value::{ExtValue, Sep};
use super::{
    ExtRow, ANGLE, CENTER, COLOR, LENGTH_ANY, LENGTH_NON_NEGATIVE, NONE, NORMAL, NUMBER_ANY,
    NUMBER_NON_NEGATIVE, PERCENT_NON_NEGATIVE, PERCENT_UNBOUNDED, URL,
};
use crate::computed::types::{clamp_zoom, ColorRef, LengthPct};
use crate::computed::StylePool;
use crate::syntax::tokenizer::unescape_css;

pub static ROWS: &[ExtRow] = rows! {
    Perspective => "none", PERSPECTIVE;
    PerspectiveOrigin => "50% 50%", POSITION;
    Rotate => "none", ROTATE;
    Scale => "none", SCALE;
    Translate => "none", TRANSLATE;
    TransformOrigin => "50% 50%", TRANSFORM_ORIGIN;
    Zoom => "1", ZOOM;
    ImageOrientation => "from-image", IMAGE_ORIENTATION;
    BackdropFilter => "none", BACKDROP_FILTER;
    BoxShadowBlur => "0px", BOX_SHADOW_BLUR;
    BoxShadowColor => "currentcolor", BOX_SHADOW_COLOR;
    BoxShadowOffset => "none", BOX_SHADOW_OFFSET;
    BoxShadowPosition => "outset", BOX_SHADOW_POSITION;
    BoxShadowSpread => "0px", BOX_SHADOW_SPREAD;
};

static AXIS: Syntax = Syntax::Keywords(&["x", "y", "z"]);
static IMAGE_ORIENTATION: Syntax = Syntax::Keywords(&["from-image", "none"]);
static SHADOW_POSITION: Syntax = Syntax::Keywords(&["inset", "outset"]);

static PERSPECTIVE: Syntax = Syntax::OneOf(&[NONE, LENGTH_NON_NEGATIVE]);
static POSITION: Syntax = Syntax::Custom(parse_position_value);
static ROTATE: Syntax = Syntax::Custom(parse_rotate_value);
static SCALE: Syntax = Syntax::Custom(parse_scale_value);
static TRANSLATE: Syntax = Syntax::Custom(parse_translate_value);
static TRANSFORM_ORIGIN: Syntax = Syntax::Custom(parse_transform_origin_value);
static ZOOM_INPUT: Syntax = Syntax::OneOf(&[NORMAL, PERCENT_NON_NEGATIVE, NUMBER_NON_NEGATIVE]);
static ZOOM: Syntax = Syntax::Map(&ZOOM_INPUT, zoom_number);
static FILTER_ITEM: Syntax = Syntax::Custom(parse_filter);
static BACKDROP_FILTER: Syntax = Syntax::OneOf(&[NONE, space_repeat(&FILTER_ITEM, usize::MAX)]);
static OFFSET_ITEM: Syntax = Syntax::Custom(parse_box_shadow_offset);
static BOX_SHADOW_OFFSET: Syntax = comma_repeat(&OFFSET_ITEM, usize::MAX);
static BOX_SHADOW_BLUR: Syntax = comma_repeat(&LENGTH_NON_NEGATIVE, usize::MAX);
static BOX_SHADOW_COLOR: Syntax = comma_repeat(&COLOR, usize::MAX);
static BOX_SHADOW_POSITION: Syntax = comma_repeat(&SHADOW_POSITION, usize::MAX);
static BOX_SHADOW_SPREAD: Syntax = comma_repeat(&LENGTH_ANY, usize::MAX);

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
    match try_part(&PERCENT_UNBOUNDED, input, pool, ctx) {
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
    let number = if number == 0.0 { 1.0 } else { number };
    (number.is_finite() && number > 0.0).then(|| ExtValue::Number(clamp_zoom(number)))
}

/// `perspective-origin`: the computed positions, after the three-value part check.
fn parse_position_value(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let (x, y) = parse_pos_pair(input, pool, ctx)?;
    let x = position_value(x, pool);
    let y = position_value(y, pool);
    Some(list(vec![ExtValue::LengthPct(x), ExtValue::LengthPct(y)]))
}

/// `TransformOrigin::parse`: two components and an optional depth.
#[inline(never)]
fn parse_origin_triple(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(PosPart, PosPart, f32)> {
    if let Some(x) = parse_pos_part(true, false, input, pool, ctx) {
        if let Some(y) = parse_pos_part(false, false, input, pool, ctx) {
            return Some((x, y, next_depth(input, pool, ctx)));
        }
        if matches!(x, PosPart::Center) {
            if let Some(x) = parse_side(true, false, input, pool, ctx) {
                let depth = next_depth(input, pool, ctx);
                return Some((x, PosPart::Center, depth));
            }
        }
        return Some((x, PosPart::Center, 0.0));
    }
    let y = parse_side(false, false, input, pool, ctx)?;
    let x = match parse_side(true, false, input, pool, ctx) {
        Some(x) => x,
        None if keyword_part(&CENTER, input, pool, ctx).is_some() => PosPart::Center,
        None => return Some((PosPart::Center, y, 0.0)),
    };
    Some((x, y, next_depth(input, pool, ctx)))
}

/// `transform-origin`: horizontal, vertical, then the depth in pixels.
fn parse_transform_origin_value(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let (x, y, depth) = parse_origin_triple(input, pool, ctx)?;
    let x = position_value(x, pool);
    let y = position_value(y, pool);
    let mut items = vec![ExtValue::LengthPct(x), ExtValue::LengthPct(y)];
    if depth != 0.0 {
        items.push(ExtValue::Px(depth));
    }
    Some(list(items))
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

/// Four rotation numbers, outlined because the zero-vector case is rare.
#[inline(never)]
fn rotate_numbers(x: f32, y: f32, z: f32, angle: f32) -> ExtValue {
    list(vec![
        ExtValue::Number(x),
        ExtValue::Number(y),
        ExtValue::Number(z),
        ExtValue::Angle(angle),
    ])
}

/// `Rotate::to_css`: axis keywords, a plain angle for the z axis, else three numbers.
#[inline(never)]
fn rotate_3d(x: f32, y: f32, z: f32, angle: f32) -> ExtValue {
    if x == 0.0 && y == 0.0 && z == 0.0 {
        return rotate_numbers(x, y, z, angle);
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
    rotate_numbers(x, y, z, angle)
}

/// The axis of `rotate`, either a keyword or three numbers.
#[inline(never)]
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
    let tx = length_pct_part(input, pool, ctx)?;
    let ty = length_pct_part(input, pool, ctx);
    let tz = ty.and_then(|_| next_px(input, pool, ctx)).unwrap_or(0.0);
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
    const NAMES: &str =
        "blur brightness contrast drop-shadow grayscale hue-rotate invert opacity saturate sepia";
    NAMES.split(' ').find(|k| crate::ascii::eq_ci(k, name))
}

/// A filter factor: `NonNegativeFactor`, or `ZeroToOneFactor` when clamped.
#[inline(never)]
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
#[inline(never)]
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
#[inline(never)]
fn drop_shadow(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let color = try_part(&COLOR, input, pool, ctx);
    let horizontal = try_part(&LENGTH_ANY, input, pool, ctx)?;
    let vertical = try_part(&LENGTH_ANY, input, pool, ctx)?;
    let blur = try_part(&LENGTH_NON_NEGATIVE, input, pool, ctx).unwrap_or(ExtValue::Px(0.0));
    let color = color.or_else(|| try_part(&COLOR, input, pool, ctx));
    let color = color.unwrap_or(ExtValue::Color(ColorRef::CURRENT));
    Some(list(vec![color, horizontal, vertical, blur]))
}

/// One filter function, or a `url()` reference (Filter::parse).
#[inline(never)]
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
mod tests;
