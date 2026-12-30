// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Borders, outlines, shadows and corner shapes from a Sand computed style.

use sand::computed::{BorderStyle, ColorRef, OutlineStyle, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};

use super::{resolve_color, resolve_length};
use crate::borders_shadows::{BorderSpec, BorderStyleKind, CornerRadius, CornerShape};
use crate::border_spec::{border_widths_visible, corner_shape_from_k, empty_border_spec, OutlineSpec};
use crate::radii::padding_clip_elliptical_radii_from;
use crate::{BoxShadowParams, Rgba8};

const BORDER_STYLES: [BorderStyle; 10] = [
    BorderStyle::None,
    BorderStyle::Hidden,
    BorderStyle::Dotted,
    BorderStyle::Dashed,
    BorderStyle::Solid,
    BorderStyle::Double,
    BorderStyle::Groove,
    BorderStyle::Ridge,
    BorderStyle::Inset,
    BorderStyle::Outset,
];

pub(crate) fn border_style_kind(style: BorderStyle) -> BorderStyleKind {
    match style {
        BorderStyle::None | BorderStyle::Hidden => BorderStyleKind::None,
        BorderStyle::Dotted => BorderStyleKind::Dotted,
        BorderStyle::Dashed => BorderStyleKind::Dashed,
        BorderStyle::Solid => BorderStyleKind::Solid,
        BorderStyle::Double => BorderStyleKind::Double,
        BorderStyle::Groove => BorderStyleKind::Groove,
        BorderStyle::Ridge => BorderStyleKind::Ridge,
        BorderStyle::Inset => BorderStyleKind::Inset,
        BorderStyle::Outset => BorderStyleKind::Outset,
    }
}

fn keyword_border_style(name: &str) -> Option<BorderStyle> {
    BORDER_STYLES
        .into_iter()
        .find(|style| style.as_str() == name)
}

/// Resolved `column-rule` stroke: width in px and color, or `None` when hidden/none/zero.
pub fn extract_column_rule(pool: &StylePool, style: StyleId) -> Option<(f32, Rgba8)> {
    let ext = pool.get(style).ext;
    let kind = match pool.ext_value(ext, PropertyId::ColumnRuleStyle) {
        None => BorderStyleKind::None,
        Some(ExtValue::Keyword(name)) => border_style_kind(keyword_border_style(name)?),
        Some(_) => return None,
    };
    if kind == BorderStyleKind::None {
        return None;
    }
    let width = match pool.ext_value(ext, PropertyId::ColumnRuleWidth) {
        None => 3.0,
        Some(ExtValue::Px(px)) => *px,
        Some(_) => return None,
    };
    if width <= 0.0 || !width.is_finite() {
        return None;
    }
    let color = match pool.ext_value(ext, PropertyId::ColumnRuleColor) {
        None => ColorRef::CURRENT,
        Some(ExtValue::Color(color)) => *color,
        Some(_) => return None,
    };
    Some((width, resolve_color(pool, style, color)))
}

/// Extract computed border radii resolved against `border_rect`.
pub fn border_radii(
    pool: &StylePool,
    style: StyleId,
    border_rect: PhysicalRect,
) -> [CornerRadius; 4] {
    let corners = pool.paint(pool.get(style).paint).border_radius;
    let w = border_rect.width.max(0.0);
    let h = border_rect.height.max(0.0);
    corners.map(|corner| {
        CornerRadius::new(
            finite_non_negative(resolve_length(pool, corner.x, w)),
            finite_non_negative(resolve_length(pool, corner.y, h)),
        )
    })
}

fn finite_non_negative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Padding-box elliptical radii preserving horizontal and vertical axes.
pub fn padding_clip_elliptical_radii(
    pool: &StylePool,
    style: StyleId,
    border_rect: PhysicalRect,
) -> [CornerRadius; 4] {
    let radii = border_radii(pool, style, border_rect);
    if radii.iter().all(|r| r.is_zero()) {
        return radii;
    }
    padding_clip_elliptical_radii_from(radii, computed_border_widths(pool, style))
}

/// Padding-box radii used for overflow clipping.
pub fn padding_clip_radii(pool: &StylePool, style: StyleId, border_rect: PhysicalRect) -> [f32; 4] {
    padding_clip_elliptical_radii(pool, style, border_rect).map(|r| r.rx.max(r.ry).max(0.0))
}

/// Extract computed used border widths in CSS pixels.
pub fn computed_border_widths(pool: &StylePool, style: StyleId) -> PhysicalEdges {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let side = |index: usize| {
        if matches!(
            paint.border_style[index],
            BorderStyle::None | BorderStyle::Hidden
        ) {
            0.0
        } else {
            box_.border_width[index].max(0.0)
        }
    };
    PhysicalEdges {
        top: side(0),
        right: side(1),
        bottom: side(2),
        left: side(3),
    }
}

/// Extract a full computed border specification.
pub fn extract_border_spec(
    pool: &StylePool,
    style: StyleId,
    widths: PhysicalEdges,
    border_rect: PhysicalRect,
) -> BorderSpec {
    if !border_widths_visible(widths) {
        return empty_border_spec(widths);
    }
    let radii = border_radii(pool, style, border_rect);
    extract_border_spec_with_radii(pool, style, widths, radii)
}

/// Extract a border specification with border radii already resolved.
pub fn extract_border_spec_with_radii(
    pool: &StylePool,
    style: StyleId,
    widths: PhysicalEdges,
    radii: [CornerRadius; 4],
) -> BorderSpec {
    if !border_widths_visible(widths) {
        return empty_border_spec(widths);
    }
    let paint = pool.paint(pool.get(style).paint);
    BorderSpec {
        widths,
        colors: paint
            .border_color
            .map(|color| resolve_color(pool, style, color)),
        styles: paint.border_style.map(border_style_kind),
        radii,
        corner_shapes: border_corner_shapes(pool, style),
    }
}

/// Extract computed `corner-shape` values in top-left, top-right, bottom-right, bottom-left order.
pub fn border_corner_shapes(pool: &StylePool, style: StyleId) -> [CornerShape; 4] {
    let ext = pool.get(style).ext;
    let k = |prop| corner_k(pool.ext_value(ext, prop));
    [
        corner_shape_from_k(k(PropertyId::CornerTopLeftShape)),
        corner_shape_from_k(k(PropertyId::CornerTopRightShape)),
        corner_shape_from_k(k(PropertyId::CornerBottomRightShape)),
        corner_shape_from_k(k(PropertyId::CornerBottomLeftShape)),
    ]
}

fn corner_k(value: Option<&ExtValue>) -> f32 {
    match value {
        None => 1.0,
        Some(ExtValue::Func {
            name: "superellipse",
            args,
        }) => match args.as_ref() {
            ExtValue::Number(k) => *k,
            ExtValue::Keyword("infinity") => f32::INFINITY,
            ExtValue::Keyword("-infinity") => f32::NEG_INFINITY,
            _ => f32::NAN,
        },
        Some(_) => f32::NAN,
    }
}

/// Extract computed box-shadow list.
pub fn extract_box_shadows(
    pool: &StylePool,
    style: StyleId,
    border_rect: PhysicalRect,
    radii: [CornerRadius; 4],
) -> Vec<BoxShadowParams> {
    let box_ = pool.get(style);
    let effects = pool.effects(pool.paint(box_.paint).effects);
    if effects.box_shadows.is_empty() {
        return Vec::new();
    }
    let circular = radii.map(|r| r.rx.max(r.ry).max(0.0));
    let mut radii_xy = [0.0_f32; 8];
    for (index, radius) in radii.iter().enumerate() {
        radii_xy[index * 2] = radius.rx.max(0.0);
        radii_xy[index * 2 + 1] = radius.ry.max(0.0);
    }
    effects
        .box_shadows
        .iter()
        .map(|shadow| BoxShadowParams {
            rect: border_rect,
            radii: circular,
            radii_xy: Some(radii_xy),
            offset_x: shadow.offset_x,
            offset_y: shadow.offset_y,
            blur_radius: shadow.blur,
            spread_radius: shadow.spread,
            color: resolve_color(pool, style, shadow.color),
            inset: shadow.inset,
        })
        .collect()
}

/// Extract computed outline properties when the outline is visible.
pub fn extract_outline(pool: &StylePool, style: StyleId) -> Option<OutlineSpec> {
    let paint = pool.paint(pool.get(style).paint);
    let width = paint.outline_width;
    if width <= 0.0 {
        return None;
    }
    let kind = match paint.outline_style {
        OutlineStyle::Auto => BorderStyleKind::Solid,
        OutlineStyle::Style(inner) => border_style_kind(inner),
    };
    if kind == BorderStyleKind::None {
        return None;
    }
    let color = resolve_color(pool, style, paint.outline_color);
    if color.is_transparent() {
        return None;
    }
    let offset = paint.outline_offset;
    Some(OutlineSpec {
        width,
        offset: if offset.is_finite() { offset } else { 0.0 },
        style: kind,
        color,
    })
}

/// The `background-color` value of `style`.
pub fn background_color(pool: &StylePool, style: StyleId) -> Rgba8 {
    let paint = pool.paint(pool.get(style).paint);
    resolve_color(pool, style, paint.background_color)
}

#[cfg(test)]
mod tests;
