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
use crate::style_extract::{
    border_widths_visible, corner_shape_from_k, empty_border_spec,
    padding_clip_elliptical_radii_from, OutlineSpec,
};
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
mod tests {
    use super::*;
    use crate::sand_style::test_support::{stylo, with_sand};
    use crate::style_extract as sx;

    const RECT: PhysicalRect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
    };
    const RADII: [CornerRadius; 4] = [
        CornerRadius::new(4.0, 6.0),
        CornerRadius::new(2.0, 3.0),
        CornerRadius::new(0.0, 0.0),
        CornerRadius::new(8.0, 4.0),
    ];

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() <= 1e-3
    }

    fn assert_radii(actual: [CornerRadius; 4], expected: [CornerRadius; 4], css: &str) {
        for (index, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
            let same = close(a.rx, e.rx) && close(a.ry, e.ry);
            assert!(same, "{css} {index}: {expected:?} != {actual:?}");
        }
    }

    fn assert_edges(actual: PhysicalEdges, expected: PhysicalEdges, css: &str) {
        let same = close(actual.top, expected.top)
            && close(actual.right, expected.right)
            && close(actual.bottom, expected.bottom)
            && close(actual.left, expected.left);
        assert!(same, "{css}: expected {expected:?}, got {actual:?}");
    }

    fn assert_shape(actual: CornerShape, expected: CornerShape, css: &str) {
        let same = match (actual, expected) {
            (CornerShape::Superellipse(a), CornerShape::Superellipse(e)) => close(a, e),
            (a, e) => a == e,
        };
        assert!(same, "{css}: expected {expected:?}, got {actual:?}");
    }

    fn assert_spec(actual: BorderSpec, expected: BorderSpec, css: &str) {
        assert_edges(actual.widths, expected.widths, css);
        assert_eq!(actual.colors, expected.colors, "{css}");
        assert_eq!(actual.styles, expected.styles, "{css}");
        assert_radii(actual.radii, expected.radii, css);
        let (shapes, expected_shapes) = (actual.corner_shapes, expected.corner_shapes);
        for index in 0..4 {
            assert_shape(shapes[index], expected_shapes[index], css);
        }
    }

    #[test]
    fn column_rule_matches_stylo() {
        let cases = [
            "",
            "color: blue; column-rule-style: solid;",
            "color: blue; column-rule: 2px solid red;",
            "column-rule: 4px dashed currentcolor;",
            "column-rule: thin dotted rgb(1, 2, 3);",
            "column-rule-style: hidden;",
            "column-rule-width: 0px; column-rule-style: solid;",
        ];
        for css in cases {
            let (_, cv) = stylo(css);
            let expected = sx::extract_column_rule(&cv);
            let actual = with_sand(css, |pool, style| extract_column_rule(pool, style));
            match (actual, expected) {
                (Some((aw, ac)), Some((ew, ec))) => {
                    assert!(
                        close(aw, ew) && ac == ec,
                        "{css}: expected {expected:?}, got {actual:?}"
                    )
                }
                (None, None) => {}
                _ => panic!("{css}: expected {expected:?}, got {actual:?}"),
            }
        }
    }

    #[test]
    fn border_radii_match_stylo() {
        let cases = [
            "",
            "border-radius: 10px 20px 30px 40px;",
            "border-radius: 10% 20% / 30% 40%;",
            "border-radius: calc(10px + 5%) calc(2px + 1%) / 8px 12%;",
            "border-radius: 0 5px;",
        ];
        for css in cases {
            let (_, cv) = stylo(css);
            let expected = sx::border_radii(&cv, RECT);
            let actual = with_sand(css, |pool, style| border_radii(pool, style, RECT));
            assert_radii(actual, expected, css);
        }
    }

    #[test]
    fn padding_clip_radii_match_stylo() {
        let cases = [
            "",
            "border: 4px solid; border-radius: 10px 8px 12px 6px / 8px 6px 10px 4px;",
            "border-width: 2px 4px 6px 8px; border-style: solid; border-radius: 10% 20%;",
        ];
        for css in cases {
            let (_, cv) = stylo(css);
            let expected = sx::padding_clip_elliptical_radii(&cv, RECT);
            let actual = with_sand(css, |pool, style| {
                padding_clip_elliptical_radii(pool, style, RECT)
            });
            assert_radii(actual, expected, css);
            let expected = sx::padding_clip_radii(&cv, RECT);
            let actual = with_sand(css, |pool, style| padding_clip_radii(pool, style, RECT));
            for (index, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
                let same = close(*a, *e);
                assert!(same, "{css} {index}: {expected:?} != {actual:?}");
            }
        }
    }

    #[test]
    fn border_widths_match_stylo() {
        let cases = [
            "",
            "border: 2px solid red;",
            "border-width: 2px 4px 6px 8px; border-style: solid dashed dotted double;",
            "border-top: 3px solid; border-left: 2px dotted;",
            "border: calc(2px + 2px) solid;",
        ];
        for css in cases {
            let (_, cv) = stylo(css);
            let expected = sx::computed_border_widths(&cv);
            let actual = with_sand(css, |pool, style| computed_border_widths(pool, style));
            assert_edges(actual, expected, css);
        }
    }

    #[test]
    fn border_specs_match_stylo() {
        let cases = [
            "",
            "border: 2px solid red;",
            "color: blue; border: 2px solid currentcolor; border-right: 4px dashed; border-radius: 5px; corner-shape: bevel scoop;",
            "border: 1px dotted rgb(1, 2, 3); border-bottom-style: none;",
        ];
        for css in cases {
            let (_, cv) = stylo(css);
            let expected = sx::extract_border_spec(&cv, sx::computed_border_widths(&cv), RECT);
            let actual = with_sand(css, |pool, style| {
                let widths = computed_border_widths(pool, style);
                extract_border_spec(pool, style, widths, RECT)
            });
            assert_spec(actual, expected, css);
            let expected =
                sx::extract_border_spec_with_radii(&cv, sx::computed_border_widths(&cv), RADII);
            let actual = with_sand(css, |pool, style| {
                let widths = computed_border_widths(pool, style);
                extract_border_spec_with_radii(pool, style, widths, RADII)
            });
            assert_spec(actual, expected, css);
        }
    }

    #[test]
    fn corner_shapes_match_stylo() {
        let cases = [
            "",
            "corner-shape: superellipse(2) bevel scoop round;",
            "corner-top-left-shape: notch; corner-top-right-shape: square;",
            "corner-bottom-right-shape: superellipse(calc(1 + 1));",
        ];
        for css in cases {
            let (_, cv) = stylo(css);
            let expected = sx::border_corner_shapes(&cv);
            let actual = with_sand(css, |pool, style| border_corner_shapes(pool, style));
            for (index, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
                assert_shape(*a, *e, &format!("{css} corner {index}"));
            }
        }
    }

    #[test]
    fn box_shadows_match_stylo() {
        let cases = [
            "",
            "box-shadow: none;",
            "box-shadow: 2px 4px 6px 1px red;",
            "color: blue; box-shadow: inset 0 0 3px currentcolor, 1px 2px 3px rgb(1, 2, 3);",
            "box-shadow: calc(1px + 2px) 1px calc(2px + 1px) 1px red;",
        ];
        for css in cases {
            let (_, cv) = stylo(css);
            let expected = sx::extract_box_shadows(&cv, RECT, RADII);
            let actual = with_sand(css, |pool, style| {
                extract_box_shadows(pool, style, RECT, RADII)
            });
            assert_eq!(actual.len(), expected.len(), "{css}");
            for (a, e) in actual.iter().zip(expected.iter()) {
                assert_eq!(a.rect, e.rect, "{css}");
                assert_eq!(a.radii, e.radii, "{css}");
                assert_eq!(a.radii_xy, e.radii_xy, "{css}");
                assert_eq!(a.color, e.color, "{css}");
                assert_eq!(a.inset, e.inset, "{css}");
                assert!(
                    close(a.offset_x, e.offset_x)
                        && close(a.offset_y, e.offset_y)
                        && close(a.blur_radius, e.blur_radius)
                        && close(a.spread_radius, e.spread_radius),
                    "{css}: expected {expected:?}, got {actual:?}"
                );
            }
        }
    }

    #[test]
    fn outlines_match_stylo() {
        let cases = [
            "",
            "outline: 2px solid red;",
            "outline: 2px solid transparent;",
            "outline: 0px solid red;",
            "outline-style: none; outline-width: 2px;",
            "color: blue; outline: auto;",
            "outline: 2px dotted rgb(1, 2, 3); outline-offset: 4px;",
            "outline: 2px solid red; outline-offset: calc(2px + 3px);",
        ];
        for css in cases {
            let (_, cv) = stylo(css);
            let expected = sx::extract_outline(&cv);
            let actual = with_sand(css, |pool, style| extract_outline(pool, style));
            match (actual, expected) {
                (Some(a), Some(e)) => assert!(
                    close(a.width, e.width)
                        && close(a.offset, e.offset)
                        && a.style == e.style
                        && a.color == e.color,
                    "{css}: expected {e:?}, got {a:?}"
                ),
                (None, None) => {}
                _ => panic!("{css}: expected {expected:?}, got {actual:?}"),
            }
        }
    }

    #[test]
    fn background_color_matches_stylo() {
        let cases = [
            "",
            "background-color: red;",
            "color: blue; background-color: currentcolor;",
            "background: transparent;",
            "background-color: rgb(1, 2, 3);",
        ];
        for css in cases {
            let (_, cv) = stylo(css);
            let expected = sx::resolve_color(
                &cv.get_background().background_color,
                &sx::current_color(&cv),
            );
            let actual = with_sand(css, |pool, style| background_color(pool, style));
            assert_eq!(actual, expected, "{css}");
        }
    }
}
