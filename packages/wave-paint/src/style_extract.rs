// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stylo computed-value extraction for paint: backgrounds, effects, borders, text.

use style::color::AbsoluteColor;
use style::properties::style_structs::{Background, Border};
use style::properties::ComputedValues;
use style::values::computed::basic_shape::{
    BasicShape, ClipPath, FillRule, PathOrShapeFunction, Shape as ComputedShape, ShapeRadius,
};
use style::values::computed::image::LineDirection;
use style::values::computed::{
    BackgroundClip, BackgroundOrigin, BackgroundRepeat, BackgroundSize, Blend, BoxShadow, Color,
    ColorOrAuto, Filter, FontStyle as StyloFontStyle, Image, Isolation, Length, LengthPercentage,
    ImageLayerAttachment, Margin, NonNegativeLengthPercentage, ObjectFit, OutlineStyle,
    PositionOrAuto, TextDecorationLine,
};
use style::values::generics::basic_shape::{
    ArcSize, ArcSweep, AxisEndPoint, CommandEndPoint, ControlPoint, ControlReference,
    GenericShapeCommand,
};
use kurbo::{BezPath, PathEl, Point};
use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use style::values::generics::image::{
    Circle, Ellipse, EndingShape, GradientFlags, GradientItem, ShapeExtent,
};
use style::values::generics::length::GenericLengthPercentageOrAuto;
use style::values::specified::box_::WillChangeBits;
use style::values::specified::position::{HorizontalPositionKeyword, VerticalPositionKeyword};
use style::Zero;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};
use wave_layout::view::{LayoutView, Piece, Rounded};
use wave_text::fonts::FontStyle;

use crate::backgrounds_text::{
    BackgroundLayer, TextDecorationFlags, TextDecorationSpec, TextShadowSpec,
};
use crate::borders_shadows::{
    build_shaped_contour, BorderSpec, BorderStyleKind, CornerRadius, CornerShape,
};
use crate::effects_replaced::EffectLayerSpec;
use crate::reference_filter::push_reference_filter;
use crate::stacking::union_rect;
use crate::{
    BlendModeKind, BoxShadowParams, ClipShape, FilterOp, GradientSpace, GradientStop,
    PaintResourceProvider, Rgba8,
};

/// Maximum gradient stops retained per gradient.
pub const MAX_GRADIENT_STOPS: usize = 256;

pub(crate) fn gradient_space(space: style::color::ColorSpace) -> GradientSpace {
    use style::color::ColorSpace as Css;
    match space {
        Css::Srgb => GradientSpace::Srgb,
        Css::Hsl => GradientSpace::Hsl,
        Css::Hwb => GradientSpace::Hwb,
        Css::Lab => GradientSpace::Lab,
        Css::Lch => GradientSpace::Lch,
        Css::Oklab => GradientSpace::Oklab,
        Css::Oklch => GradientSpace::Oklch,
        Css::SrgbLinear => GradientSpace::LinearSrgb,
        Css::DisplayP3 => GradientSpace::DisplayP3,
        Css::DisplayP3Linear => GradientSpace::LinearSrgb,
        Css::A98Rgb => GradientSpace::A98Rgb,
        Css::ProphotoRgb => GradientSpace::ProphotoRgb,
        Css::Rec2020 => GradientSpace::Rec2020,
        Css::XyzD50 => GradientSpace::XyzD50,
        Css::XyzD65 => GradientSpace::XyzD65,
    }
}

/// Convert an absolute Stylo color to sRGB 8-bit RGBA.
pub fn absolute_to_rgba8(color: &AbsoluteColor) -> Rgba8 {
    let srgb = if color.color_space == style::color::ColorSpace::Srgb {
        *color
    } else {
        color.to_color_space(style::color::ColorSpace::Srgb)
    };
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgba8::new(
        to_u8(srgb.components.0),
        to_u8(srgb.components.1),
        to_u8(srgb.components.2),
        to_u8(srgb.alpha),
    )
}

/// Resolve a computed CSS color against the element's current color.
pub fn resolve_color(color: &Color, current: &AbsoluteColor) -> Rgba8 {
    match color {
        Color::Absolute(absolute) => absolute_to_rgba8(absolute),
        _ => absolute_to_rgba8(&color.resolve_to_absolute(current)),
    }
}

/// Resolve a computed CSS color, reading the current color only when needed.
fn resolve_color_in(cv: &ComputedValues, color: &Color) -> Rgba8 {
    match color {
        Color::Absolute(absolute) => absolute_to_rgba8(absolute),
        _ => resolve_color(color, &current_color(cv)),
    }
}

/// Resolve `(weight, style, stretch)` for text painted with `cv`.
pub fn text_run_font(cv: &ComputedValues) -> (f32, FontStyle, f32) {
    let font = cv.get_font();
    (
        font.font_weight.value(),
        text_font_style(font.font_style),
        font.font_width.to_percentage().0 * 100.0,
    )
}

fn text_font_style(value: StyloFontStyle) -> FontStyle {
    if value == StyloFontStyle::ITALIC {
        return FontStyle::Italic;
    }
    let degrees = value.oblique_degrees();
    if degrees == 0.0 {
        FontStyle::Normal
    } else {
        FontStyle::Oblique(degrees)
    }
}

/// Current `color` property value for `cv`.
pub fn current_color(cv: &ComputedValues) -> AbsoluteColor {
    cv.get_inherited_text().color
}

/// Resolved `column-rule` stroke: width in px and color, or `None` when hidden/none/zero.
pub fn extract_column_rule(cv: &ComputedValues) -> Option<(f32, Rgba8)> {
    let column = cv.get_column();
    if column.column_rule_style.none_or_hidden() {
        return None;
    }
    let width = column.column_rule_width.0.to_f32_px();
    if width <= 0.0 || !width.is_finite() {
        return None;
    }
    let current = current_color(cv);
    Some((width, resolve_color(&column.column_rule_color, &current)))
}

/// The element whose computed style `node` takes: itself, or a text node's flat-tree parent.
/// Slotted text inherits from its slot, not from the light-tree parent it is written in.
pub fn resolve_element_node(doc: &Document, node: NodeId) -> Option<NodeId> {
    nearest_styled_element(doc, node, |_| true)
}

/// The nearest element around `node` that has a box, for values that are not inherited. A slot
/// is `display: contents`, so the text in it sits directly in the box around the slot.
pub fn resolve_box_element(doc: &Document, node: NodeId) -> Option<NodeId> {
    nearest_styled_element(doc, node, |cv| !cv.get_box().display.is_contents())
}

fn nearest_styled_element(
    doc: &Document,
    node: NodeId,
    accept: impl Fn(&ComputedValues) -> bool,
) -> Option<NodeId> {
    let mut current = Some(node);
    while let Some(id) = current {
        if doc.with_computed_style(id, &accept) == Some(true) {
            return Some(id);
        }
        current = flat_parent(doc, id);
    }
    None
}

/// Whether a computed style paints any background color or image.
pub fn has_background(cv: &ComputedValues) -> bool {
    let bg = cv.get_background();
    if !resolve_color_in(cv, &bg.background_color).is_transparent() {
        return true;
    }
    bg.background_image
        .0
        .iter()
        .any(|image| !matches!(image, Image::None))
}

/// Whether any background layer clips to the text glyphs.
pub fn has_background_clip_text(cv: &ComputedValues) -> bool {
    cv.get_background()
        .background_clip
        .0
        .iter()
        .any(|clip| matches!(clip, BackgroundClip::Text))
}

/// Whether an opaque border-box background hides anything painted beneath the border shape.
pub fn background_covers_border_box(cv: &ComputedValues) -> bool {
    let bg = cv.get_background();
    if resolve_color_in(cv, &bg.background_color).0[3] < 255 {
        return false;
    }
    let lists = background_lists(bg);
    let clip = lists
        .clip
        .last()
        .copied()
        .unwrap_or(BackgroundClip::BorderBox);
    matches!(clip, BackgroundClip::BorderBox)
}

/// Extract computed border radii resolved against `border_rect`.
pub fn border_radii(cv: &ComputedValues, border_rect: PhysicalRect) -> [CornerRadius; 4] {
    border_radii_of(cv.get_border(), border_rect)
}

fn border_radii_of(border: &Border, border_rect: PhysicalRect) -> [CornerRadius; 4] {
    let corners = [
        &border.border_top_left_radius,
        &border.border_top_right_radius,
        &border.border_bottom_right_radius,
        &border.border_bottom_left_radius,
    ];
    if corners
        .iter()
        .all(|corner| corner.0.width.0.is_zero() && corner.0.height.0.is_zero())
    {
        return [CornerRadius::ZERO; 4];
    }
    let w = Length::new(border_rect.width.max(0.0));
    let h = Length::new(border_rect.height.max(0.0));
    corners.map(|corner| corner_radius_from_lp(corner, w, h))
}

fn corner_radius_from_lp(
    corner: &style::values::generics::border::GenericBorderCornerRadius<
        NonNegativeLengthPercentage,
    >,
    w: Length,
    h: Length,
) -> CornerRadius {
    let rx = corner.0.width.0.resolve(w).px();
    let ry = corner.0.height.0.resolve(h).px();
    CornerRadius::new(
        if rx.is_finite() { rx.max(0.0) } else { 0.0 },
        if ry.is_finite() { ry.max(0.0) } else { 0.0 },
    )
}

fn inset_radii(
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    include_padding: bool,
) -> [CornerRadius; 4] {
    let tl = CornerRadius::new(
        radii[0].rx - border.left - if include_padding { padding.left } else { 0.0 },
        radii[0].ry - border.top - if include_padding { padding.top } else { 0.0 },
    );
    let tr = CornerRadius::new(
        radii[1].rx - border.right - if include_padding { padding.right } else { 0.0 },
        radii[1].ry - border.top - if include_padding { padding.top } else { 0.0 },
    );
    let br = CornerRadius::new(
        radii[2].rx - border.right - if include_padding { padding.right } else { 0.0 },
        radii[2].ry - border.bottom - if include_padding { padding.bottom } else { 0.0 },
    );
    let bl = CornerRadius::new(
        radii[3].rx - border.left - if include_padding { padding.left } else { 0.0 },
        radii[3].ry - border.bottom - if include_padding { padding.bottom } else { 0.0 },
    );
    [tl, tr, br, bl].map(|r| CornerRadius::new(r.rx.max(0.0), r.ry.max(0.0)))
}

pub(crate) fn rounded_clip_shape(rect: PhysicalRect, radii: [CornerRadius; 4]) -> ClipShape {
    if radii.iter().all(|r| r.is_zero()) {
        return ClipShape::Rect(rect);
    }
    if radii.iter().all(|r| (r.rx - r.ry).abs() <= f32::EPSILON) {
        return ClipShape::RoundedRect {
            rect,
            radii: radii.map(|r| r.rx.max(0.0)),
        };
    }
    ClipShape::RoundedRectElliptical { rect, radii }
}

/// Padding-box elliptical radii preserving horizontal and vertical axes.
pub fn padding_clip_elliptical_radii(
    cv: &ComputedValues,
    border_rect: PhysicalRect,
) -> [CornerRadius; 4] {
    let radii = border_radii(cv, border_rect);
    if radii.iter().all(|r| r.is_zero()) {
        return radii;
    }
    let border = computed_border_widths(cv);
    padding_clip_elliptical_radii_from(radii, border)
}

/// Padding-box elliptical radii from already-resolved border radii and widths.
pub fn padding_clip_elliptical_radii_from(
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
) -> [CornerRadius; 4] {
    if radii.iter().all(|r| r.is_zero()) {
        return radii;
    }
    inset_radii(radii, border, PhysicalEdges::default(), false)
}

/// Padding-box radii used for overflow clipping.
pub fn padding_clip_radii(cv: &ComputedValues, border_rect: PhysicalRect) -> [f32; 4] {
    padding_clip_elliptical_radii(cv, border_rect).map(|r| r.rx.max(r.ry).max(0.0))
}

fn stylo_border_style(kind: style::values::specified::BorderStyle) -> BorderStyleKind {
    use style::values::specified::BorderStyle;
    match kind {
        BorderStyle::None | BorderStyle::Hidden => BorderStyleKind::None,
        BorderStyle::Solid => BorderStyleKind::Solid,
        BorderStyle::Double => BorderStyleKind::Double,
        BorderStyle::Dotted => BorderStyleKind::Dotted,
        BorderStyle::Dashed => BorderStyleKind::Dashed,
        BorderStyle::Groove => BorderStyleKind::Groove,
        BorderStyle::Ridge => BorderStyleKind::Ridge,
        BorderStyle::Inset => BorderStyleKind::Inset,
        BorderStyle::Outset => BorderStyleKind::Outset,
    }
}

/// Extract computed used border widths in CSS pixels.
pub fn computed_border_widths(cv: &ComputedValues) -> PhysicalEdges {
    use style::values::specified::BorderStyle;
    let b = cv.get_border();
    let side = |width: &style::values::computed::BorderSideWidth, style: BorderStyle| {
        if matches!(style, BorderStyle::None | BorderStyle::Hidden) {
            0.0
        } else {
            width.0.to_f32_px().max(0.0)
        }
    };
    PhysicalEdges {
        top: side(&b.border_top_width, b.border_top_style),
        right: side(&b.border_right_width, b.border_right_style),
        bottom: side(&b.border_bottom_width, b.border_bottom_style),
        left: side(&b.border_left_width, b.border_left_style),
    }
}

/// Extract a full computed border specification.
pub fn extract_border_spec(
    cv: &ComputedValues,
    widths: PhysicalEdges,
    border_rect: PhysicalRect,
) -> BorderSpec {
    if !border_widths_visible(widths) {
        return empty_border_spec(widths);
    }
    let radii = border_radii_of(cv.get_border(), border_rect);
    extract_border_spec_with_radii(cv, widths, radii)
}

/// Extract a border specification with border radii already resolved.
pub fn extract_border_spec_with_radii(
    cv: &ComputedValues,
    widths: PhysicalEdges,
    radii: [CornerRadius; 4],
) -> BorderSpec {
    if !border_widths_visible(widths) {
        return empty_border_spec(widths);
    }
    let b = cv.get_border();
    let current = current_color(cv);
    let sides = [
        (&b.border_top_color, b.border_top_style),
        (&b.border_right_color, b.border_right_style),
        (&b.border_bottom_color, b.border_bottom_style),
        (&b.border_left_color, b.border_left_style),
    ];
    BorderSpec {
        widths,
        colors: sides.map(|(color, _)| resolve_color(color, &current)),
        styles: sides.map(|(_, style)| stylo_border_style(style)),
        radii,
        corner_shapes: border_corner_shapes_of(b),
    }
}

fn border_widths_visible(widths: PhysicalEdges) -> bool {
    widths.top > 0.0 || widths.right > 0.0 || widths.bottom > 0.0 || widths.left > 0.0
}

fn empty_border_spec(widths: PhysicalEdges) -> BorderSpec {
    BorderSpec {
        widths,
        colors: [Rgba8::TRANSPARENT; 4],
        styles: [BorderStyleKind::None; 4],
        radii: [CornerRadius::ZERO; 4],
        corner_shapes: [CornerShape::Round; 4],
    }
}

fn stylo_corner_shape(shape: &style::values::computed::CornerShape) -> CornerShape {
    let k = shape.k;
    if k.is_nan() || k == 1.0 {
        CornerShape::Round
    } else if k == 0.0 {
        CornerShape::Bevel
    } else if k == -1.0 {
        CornerShape::Scoop
    } else if k == f32::INFINITY {
        CornerShape::Square
    } else if k == f32::NEG_INFINITY {
        CornerShape::Notch
    } else {
        CornerShape::Superellipse(k)
    }
}

/// Extract computed `corner-shape` values in top-left, top-right, bottom-right, bottom-left order.
pub fn border_corner_shapes(cv: &ComputedValues) -> [CornerShape; 4] {
    border_corner_shapes_of(cv.get_border())
}

fn border_corner_shapes_of(border: &Border) -> [CornerShape; 4] {
    [
        stylo_corner_shape(&border.corner_top_left_shape),
        stylo_corner_shape(&border.corner_top_right_shape),
        stylo_corner_shape(&border.corner_bottom_right_shape),
        stylo_corner_shape(&border.corner_bottom_left_shape),
    ]
}

/// Extract computed box-shadow list.
pub fn extract_box_shadows(
    cv: &ComputedValues,
    border_rect: PhysicalRect,
    radii: [CornerRadius; 4],
) -> Vec<BoxShadowParams> {
    let shadows = &cv.get_effects().box_shadow.0;
    if shadows.is_empty() {
        return Vec::new();
    }
    let current = current_color(cv);
    let circular = radii.map(|r| r.rx.max(r.ry).max(0.0));
    let mut radii_xy = [0.0_f32; 8];
    for (index, radius) in radii.iter().enumerate() {
        radii_xy[index * 2] = radius.rx.max(0.0);
        radii_xy[index * 2 + 1] = radius.ry.max(0.0);
    }
    let max = crate::DEFAULT_MAX_LAYERS as usize;
    shadows
        .iter()
        .take(max)
        .map(|shadow: &BoxShadow| BoxShadowParams {
            rect: border_rect,
            radii: circular,
            radii_xy: Some(radii_xy),
            offset_x: shadow.base.horizontal.px(),
            offset_y: shadow.base.vertical.px(),
            blur_radius: shadow.base.blur.0.px(),
            spread_radius: shadow.spread.px(),
            color: resolve_color(&shadow.base.color, &current),
            inset: shadow.inset,
        })
        .collect()
}

/// Extracted CSS outline properties.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutlineSpec {
    pub width: f32,
    pub offset: f32,
    pub style: BorderStyleKind,
    pub color: Rgba8,
}

/// Extract computed outline properties when the outline is visible.
pub fn extract_outline(cv: &ComputedValues) -> Option<OutlineSpec> {
    let outline = cv.get_outline();
    let width = outline.outline_width.0.to_f32_px();
    if width <= 0.0 {
        return None;
    }
    let style = match outline.outline_style {
        OutlineStyle::Auto => BorderStyleKind::Solid,
        OutlineStyle::BorderStyle(inner) => stylo_border_style(inner),
    };
    if style == BorderStyleKind::None {
        return None;
    }
    let current = current_color(cv);
    let color = match &outline.outline_color {
        ColorOrAuto::Color(color) => resolve_color(color, &current),
        ColorOrAuto::Auto => absolute_to_rgba8(&current),
    };
    if color.is_transparent() {
        return None;
    }
    Some(OutlineSpec {
        width,
        offset: match outline.outline_offset {
            style::values::computed::BorderSideOffset::Length(length) => length.to_f32_px(),
            style::values::computed::BorderSideOffset::Inset => 0.0,
        },
        style,
        color,
    })
}

/// Map a Stylo blend mode to the paint blend mode kind.
pub fn blend_mode(cv: &ComputedValues) -> BlendModeKind {
    match cv.get_effects().mix_blend_mode {
        Blend::Normal => BlendModeKind::Normal,
        Blend::Multiply => BlendModeKind::Multiply,
        Blend::Screen => BlendModeKind::Screen,
        Blend::Overlay => BlendModeKind::Overlay,
        Blend::Darken => BlendModeKind::Darken,
        Blend::Lighten => BlendModeKind::Lighten,
        Blend::Difference => BlendModeKind::Difference,
        Blend::Exclusion => BlendModeKind::Exclusion,
        Blend::ColorDodge => BlendModeKind::ColorDodge,
        Blend::ColorBurn => BlendModeKind::ColorBurn,
        Blend::HardLight => BlendModeKind::HardLight,
        Blend::SoftLight => BlendModeKind::SoftLight,
        Blend::Hue => BlendModeKind::Hue,
        Blend::Saturation => BlendModeKind::Saturation,
        Blend::Color => BlendModeKind::Color,
        Blend::Luminosity => BlendModeKind::Luminosity,
        _ => BlendModeKind::Normal,
    }
}

fn identity_matrix() -> [f32; 20] {
    [
        1.0, 0.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ]
}

fn brightness_matrix(factor: f32) -> [f32; 20] {
    [
        factor, 0.0, 0.0, 0.0, 0.0, //
        0.0, factor, 0.0, 0.0, 0.0, //
        0.0, 0.0, factor, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ]
}

fn contrast_matrix(factor: f32) -> [f32; 20] {
    let offset = 0.5 * (1.0 - factor);
    [
        factor, 0.0, 0.0, 0.0, offset, //
        0.0, factor, 0.0, 0.0, offset, //
        0.0, 0.0, factor, 0.0, offset, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ]
}

fn invert_matrix(amount: f32) -> [f32; 20] {
    let scale = 1.0 - 2.0 * amount;
    [
        scale, 0.0, 0.0, 0.0, amount, //
        0.0, scale, 0.0, 0.0, amount, //
        0.0, 0.0, scale, 0.0, amount, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ]
}

fn alpha_matrix(amount: f32) -> [f32; 20] {
    let mut m = identity_matrix();
    m[18] = amount;
    m
}

fn grayscale_matrix(amount: f32) -> [f32; 20] {
    let m = [
        0.2126, 0.7152, 0.0722, 0.0, 0.0, //
        0.2126, 0.7152, 0.0722, 0.0, 0.0, //
        0.2126, 0.7152, 0.0722, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ];
    lerp_matrix(amount, m)
}

fn sepia_matrix(amount: f32) -> [f32; 20] {
    let m = [
        0.393, 0.769, 0.189, 0.0, 0.0, //
        0.349, 0.686, 0.168, 0.0, 0.0, //
        0.272, 0.534, 0.131, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ];
    lerp_matrix(amount, m)
}

fn saturate_matrix(amount: f32) -> [f32; 20] {
    [
        0.213 + 0.787 * amount,
        0.715 - 0.715 * amount,
        0.072 - 0.072 * amount,
        0.0,
        0.0, //
        0.213 - 0.213 * amount,
        0.715 + 0.285 * amount,
        0.072 - 0.072 * amount,
        0.0,
        0.0, //
        0.213 - 0.213 * amount,
        0.715 - 0.715 * amount,
        0.072 + 0.928 * amount,
        0.0,
        0.0, //
        0.0,
        0.0,
        0.0,
        1.0,
        0.0, //
    ]
}

fn hue_rotate_matrix(radians: f32) -> [f32; 20] {
    let (sin, cos) = radians.sin_cos();
    [
        0.213 + cos * 0.787 - sin * 0.213,
        0.715 - cos * 0.715 - sin * 0.715,
        0.072 - cos * 0.072 + sin * 0.928,
        0.0,
        0.0,
        0.213 - cos * 0.213 + sin * 0.143,
        0.715 + cos * 0.285 + sin * 0.140,
        0.072 - cos * 0.072 - sin * 0.283,
        0.0,
        0.0,
        0.213 - cos * 0.213 - sin * 0.787,
        0.715 - cos * 0.715 + sin * 0.715,
        0.072 + cos * 0.928 + sin * 0.072,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
    ]
}

fn lerp_matrix(amount: f32, target: [f32; 20]) -> [f32; 20] {
    let identity = identity_matrix();
    let amount = amount.clamp(0.0, 1.0);
    std::array::from_fn(|i| identity[i] + (target[i] - identity[i]) * amount)
}

fn convert_filters(
    list: &style::values::generics::effects::GenericFilter<
        style::values::computed::Angle,
        f32,
        Length,
        style::values::computed::SimpleShadow,
        style::values::computed::url::ComputedUrl,
    >,
    current: &AbsoluteColor,
) -> Option<FilterOp> {
    match list {
        Filter::Blur(length) => Some(FilterOp::GaussianBlur(length.0.px())),
        Filter::Brightness(factor) => Some(FilterOp::ColorMatrix(brightness_matrix(factor.0))),
        Filter::Contrast(factor) => Some(FilterOp::ColorMatrix(contrast_matrix(factor.0))),
        Filter::Grayscale(amount) => Some(FilterOp::ColorMatrix(grayscale_matrix(amount.0))),
        Filter::HueRotate(angle) => Some(FilterOp::ColorMatrix(hue_rotate_matrix(angle.radians()))),
        Filter::Invert(amount) => Some(FilterOp::ColorMatrix(invert_matrix(amount.0))),
        Filter::Opacity(amount) => Some(FilterOp::ColorMatrix(alpha_matrix(amount.0))),
        Filter::Saturate(amount) => Some(FilterOp::ColorMatrix(saturate_matrix(amount.0))),
        Filter::Sepia(amount) => Some(FilterOp::ColorMatrix(sepia_matrix(amount.0))),
        Filter::DropShadow(shadow) => Some(FilterOp::DropShadow {
            dx: shadow.horizontal.px(),
            dy: shadow.vertical.px(),
            blur: shadow.blur.0.px(),
            color: resolve_color(&shadow.color, current),
        }),
        Filter::Url(_) => None,
    }
}

fn extract_filters(cv: &ComputedValues, doc: &Document) -> Vec<FilterOp> {
    lower_filter_list(&cv.get_effects().filter.0, cv, doc)
}

fn extract_backdrop_filters(cv: &ComputedValues, doc: &Document) -> Vec<FilterOp> {
    lower_filter_list(&cv.get_effects().backdrop_filter.0, cv, doc)
}

fn lower_filter_list(filters: &[Filter], cv: &ComputedValues, doc: &Document) -> Vec<FilterOp> {
    let current = current_color(cv);
    let max = crate::DEFAULT_MAX_LAYERS as usize;
    let mut ops = Vec::with_capacity(filters.len().min(max));
    for filter in filters {
        if ops.len() >= max {
            break;
        }
        match filter {
            Filter::Url(url) => {
                push_reference_filter(url, doc, &mut ops);
                ops.truncate(max);
            }
            _ => ops.extend(convert_filters(filter, &current)),
        }
    }
    ops
}

fn geometry_box_rect(
    box_kind: style::values::generics::basic_shape::ShapeGeometryBox,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    margin_rect: PhysicalRect,
) -> PhysicalRect {
    use style::values::generics::basic_shape::{ShapeBox, ShapeGeometryBox};
    match box_kind {
        ShapeGeometryBox::ElementDependent => border_rect,
        ShapeGeometryBox::FillBox => content_rect,
        ShapeGeometryBox::StrokeBox | ShapeGeometryBox::ViewBox => border_rect,
        ShapeGeometryBox::ShapeBox(ShapeBox::BorderBox) => border_rect,
        ShapeGeometryBox::ShapeBox(ShapeBox::PaddingBox) => padding_rect,
        ShapeGeometryBox::ShapeBox(ShapeBox::ContentBox) => content_rect,
        ShapeGeometryBox::ShapeBox(ShapeBox::MarginBox) => margin_rect,
    }
}

fn resolve_ellipse_radius(
    radius: &ShapeRadius,
    reference: f32,
    center: [f32; 2],
    box_rect: PhysicalRect,
    horizontal: bool,
) -> f32 {
    match radius {
        ShapeRadius::Length(lp) => lp.0.resolve(Length::new(reference)).px().max(0.0),
        ShapeRadius::ClosestSide => {
            if horizontal {
                let cx = center[0] - box_rect.x;
                cx.min(box_rect.width - cx).max(0.0)
            } else {
                let cy = center[1] - box_rect.y;
                cy.min(box_rect.height - cy).max(0.0)
            }
        }
        ShapeRadius::FarthestSide => {
            if horizontal {
                let cx = center[0] - box_rect.x;
                cx.max(box_rect.width - cx).max(0.0)
            } else {
                let cy = center[1] - box_rect.y;
                cy.max(box_rect.height - cy).max(0.0)
            }
        }
        ShapeRadius::ClosestCorner | ShapeRadius::FarthestCorner => {
            resolve_shape_radius(radius, reference, center, box_rect)
        }
    }
}

fn resolve_shape_radius(
    radius: &ShapeRadius,
    reference: f32,
    center: [f32; 2],
    box_rect: PhysicalRect,
) -> f32 {
    match radius {
        ShapeRadius::Length(lp) => lp.0.resolve(Length::new(reference)).px().max(0.0),
        ShapeRadius::ClosestSide => {
            let cx = center[0] - box_rect.x;
            let cy = center[1] - box_rect.y;
            cx.min(box_rect.width - cx)
                .min(cy)
                .min(box_rect.height - cy)
                .max(0.0)
        }
        ShapeRadius::FarthestSide => {
            let cx = center[0] - box_rect.x;
            let cy = center[1] - box_rect.y;
            cx.max(box_rect.width - cx)
                .max(cy)
                .max(box_rect.height - cy)
                .max(0.0)
        }
        ShapeRadius::ClosestCorner | ShapeRadius::FarthestCorner => {
            let corners = [
                (box_rect.x, box_rect.y),
                (box_rect.x + box_rect.width, box_rect.y),
                (box_rect.x + box_rect.width, box_rect.y + box_rect.height),
                (box_rect.x, box_rect.y + box_rect.height),
            ];
            let dists = corners.map(|(x, y)| (x - center[0]).hypot(y - center[1]));
            if matches!(radius, ShapeRadius::ClosestCorner) {
                dists.into_iter().fold(f32::INFINITY, f32::min)
            } else {
                dists.into_iter().fold(0.0_f32, f32::max)
            }
        }
    }
}

fn resolve_shape_center(position: &PositionOrAuto, rect: PhysicalRect) -> [f32; 2] {
    match position {
        PositionOrAuto::Auto => [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5],
        PositionOrAuto::Position(pos) => [
            rect.x + pos.horizontal.resolve(Length::new(rect.width)).px(),
            rect.y + pos.vertical.resolve(Length::new(rect.height)).px(),
        ],
    }
}

fn resolve_lp_f64(lp: &LengthPercentage, basis: f32) -> f64 {
    f64::from(lp.resolve(Length::new(basis.max(0.0))).px())
}

fn append_svg_arc(
    path: &mut BezPath,
    from: (f64, f64),
    to: (f64, f64),
    rx: f64,
    ry: f64,
    x_rotation: f64,
    large_arc: bool,
    sweep: bool,
) {
    let arc = kurbo::SvgArc {
        from: Point::new(from.0, from.1),
        to: Point::new(to.0, to.1),
        radii: kurbo::Vec2::new(rx, ry),
        x_rotation,
        large_arc,
        sweep,
    };
    match kurbo::Arc::from_svg_arc(&arc) {
        Some(arc) => arc.to_cubic_beziers(0.25, |c1, c2, p| path.curve_to(c1, c2, p)),
        None => {
            path.line_to(to);
        }
    }
}

fn signed_area(points: &[Point]) -> f64 {
    let mut sum = 0.0;
    for index in 0..points.len() {
        let a = points[index];
        let b = points[(index + 1) % points.len()];
        sum += a.x * b.y - b.x * a.y;
    }
    sum * 0.5
}

fn cycle_bounds(cycle: &[Point]) -> [f64; 4] {
    let mut bounds = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for point in cycle {
        bounds[0] = bounds[0].min(point.x);
        bounds[1] = bounds[1].min(point.y);
        bounds[2] = bounds[2].max(point.x);
        bounds[3] = bounds[3].max(point.y);
    }
    bounds
}
fn point_in_bounds(bounds: [f64; 4], point: Point) -> bool {
    point.x >= bounds[0] && point.y >= bounds[1] && point.x <= bounds[2] && point.y <= bounds[3]
}

fn point_in_polygon(point: Point, polygon: &[Point]) -> bool {
    let mut inside = false;
    let mut previous = polygon.len().saturating_sub(1);
    for (index, current) in polygon.iter().enumerate() {
        let a = *current;
        let b = polygon[previous];
        let crosses = (a.y > point.y) != (b.y > point.y);
        let x = (b.x - a.x) * (point.y - a.y) / (b.y - a.y) + a.x;
        if crosses && point.x < x {
            inside = !inside;
        }
        previous = index;
    }
    inside
}

fn split_simple_cycles(points: Vec<Point>) -> Vec<Vec<Point>> {
    let mut cycles = Vec::new();
    let mut stack: Vec<Point> = Vec::new();
    for point in points {
        let existing = stack
            .iter()
            .position(|q| (q.x - point.x).abs() < 1e-6 && (q.y - point.y).abs() < 1e-6);
        if let Some(index) = existing {
            if stack.len().saturating_sub(index) >= 3 {
                cycles.push(stack[index..].to_vec());
            }
            stack.truncate(index + 1);
        } else {
            stack.push(point);
        }
    }
    if stack.len() >= 3 {
        cycles.push(stack);
    }
    cycles
}

const MAX_CLIP_PATH_POINTS: usize = 2048;
/// Coordinates beyond this make kurbo's 0.25px flattening subdivide without bound.
const MAX_CLIP_PATH_COORD: f64 = 1e6;
/// Cycles above this make the O(C^2) containment pass too slow.
const MAX_CLIP_PATH_CYCLES: usize = 512;
/// Normalized even-odd paths one thread keeps for the shapes that repeat across a paint.
const EVENODD_CACHE_ENTRIES: usize = 16;
/// Inputs above this element count are normalized without being cached.
const EVENODD_CACHE_MAX_ELEMENTS: usize = 512;

std::thread_local! {
    static EVENODD_CACHE: RefCell<Vec<(u64, BezPath, BezPath)>> = RefCell::new(Vec::new());
}

fn hash_point(point: Point, tag: u8, hasher: &mut impl Hasher) {
    tag.hash(hasher);
    point.x.to_bits().hash(hasher);
    point.y.to_bits().hash(hasher);
}

fn hash_path(path: &BezPath) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    path.elements().len().hash(&mut hasher);
    for element in path.elements() {
        match *element {
            PathEl::MoveTo(point) => hash_point(point, 0, &mut hasher),
            PathEl::LineTo(point) => hash_point(point, 1, &mut hasher),
            PathEl::QuadTo(control, point) => {
                hash_point(control, 2, &mut hasher);
                hash_point(point, 2, &mut hasher);
            }
            PathEl::CurveTo(control1, control2, point) => {
                hash_point(control1, 3, &mut hasher);
                hash_point(control2, 3, &mut hasher);
                hash_point(point, 3, &mut hasher);
            }
            PathEl::ClosePath => 4u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

/// Normalize an even-odd path into disjoint subpaths, reusing the result for a repeated shape.
fn normalize_evenodd(path: &mut BezPath) -> bool {
    if path.elements().len() > EVENODD_CACHE_MAX_ELEMENTS {
        return normalize_evenodd_uncached(path);
    }
    let key = hash_path(path);
    let current: &BezPath = path;
    let cached = EVENODD_CACHE.with(|cache| {
        let cache = cache.borrow();
        cache
            .iter()
            .find(|(hash, input, _)| *hash == key && input == current)
            .map(|(_, _, normalized)| normalized.clone())
    });
    if let Some(normalized) = cached {
        *path = normalized;
        return true;
    }
    let input = path.clone();
    if !normalize_evenodd_uncached(path) {
        return false;
    }
    let normalized = path.clone();
    EVENODD_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= EVENODD_CACHE_ENTRIES {
            cache.remove(0);
        }
        cache.push((key, input, normalized));
    });
    true
}

fn normalize_evenodd_uncached(path: &mut BezPath) -> bool {
    let mut subpaths: Vec<Vec<Point>> = Vec::new();
    let mut current: Vec<Point> = Vec::new();
    let mut total_points = 0usize;
    let mut overflow = false;
    let in_range = |p: Point| p.x.abs() <= MAX_CLIP_PATH_COORD && p.y.abs() <= MAX_CLIP_PATH_COORD;
    let bounded = path.elements().iter().all(|element| match *element {
        PathEl::MoveTo(p) | PathEl::LineTo(p) => in_range(p),
        PathEl::QuadTo(control, p) => in_range(control) && in_range(p),
        PathEl::CurveTo(control1, control2, p) => {
            in_range(control1) && in_range(control2) && in_range(p)
        }
        PathEl::ClosePath => true,
    });
    if !bounded {
        return false;
    }
    kurbo::flatten(path.elements().iter().copied(), 0.25, |el| {
        if overflow {
            return;
        }
        match el {
            PathEl::MoveTo(point) => {
                if current.len() >= 3 {
                    subpaths.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
                if total_points >= MAX_CLIP_PATH_POINTS {
                    overflow = true;
                    return;
                }
                current.push(point);
                total_points += 1;
            }
            PathEl::LineTo(point) => {
                let duplicate = current.last().is_some_and(|last| {
                    (last.x - point.x).abs() < 1e-9 && (last.y - point.y).abs() < 1e-9
                });
                if !duplicate {
                    if total_points >= MAX_CLIP_PATH_POINTS {
                        overflow = true;
                        return;
                    }
                    current.push(point);
                    total_points += 1;
                }
            }
            PathEl::ClosePath => {
                if current.len() >= 3 {
                    subpaths.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
            }
            _ => {}
        }
    });
    if overflow {
        return false;
    }
    if current.len() >= 3 {
        subpaths.push(current);
    }
    let mut cycles: Vec<Vec<Point>> = Vec::new();
    for subpath in subpaths {
        cycles.extend(split_simple_cycles(subpath));
    }
    if cycles.is_empty() {
        return true;
    }
    if cycles.len() > MAX_CLIP_PATH_CYCLES {
        return false;
    }
    let areas: Vec<f64> = cycles.iter().map(|cycle| signed_area(cycle)).collect();
    let boxes: Vec<[f64; 4]> = cycles.iter().map(|cycle| cycle_bounds(cycle)).collect();
    let mut out = BezPath::new();
    for (index, cycle) in cycles.iter().enumerate() {
        let point = cycle[0];
        let depth = cycles
            .iter()
            .enumerate()
            .filter(|(other, polygon)| {
                *other != index
                    && point_in_bounds(boxes[*other], point)
                    && point_in_polygon(point, polygon)
            })
            .count();
        let reverse = (areas[index] > 0.0) != (depth % 2 == 0);
        out.move_to(cycle[0]);
        let points: Vec<Point> = if reverse {
            cycle.iter().skip(1).rev().copied().collect()
        } else {
            cycle.iter().skip(1).copied().collect()
        };
        for point in points {
            out.line_to(point);
        }
        out.close_path();
    }
    *path = out;
    true
}

/// A coordinate of `path()`, in pixels, or of `shape()`, which can be a percentage.
trait PathLength {
    fn px(&self, basis: f32) -> f64;
}

impl PathLength for f32 {
    fn px(&self, _basis: f32) -> f64 {
        f64::from(*self)
    }
}

impl PathLength for LengthPercentage {
    fn px(&self, basis: f32) -> f64 {
        resolve_lp_f64(self, basis)
    }
}

type PathPosition<L> = style::values::generics::position::Position<L, L>;

fn path_position<L: PathLength>(position: &PathPosition<L>, rect: PhysicalRect) -> (f64, f64) {
    (
        f64::from(rect.x) + position.horizontal.px(rect.width),
        f64::from(rect.y) + position.vertical.px(rect.height),
    )
}

fn path_endpoint<L: PathLength>(
    point: &CommandEndPoint<PathPosition<L>, L>,
    rect: PhysicalRect,
    current: (f64, f64),
) -> (f64, f64) {
    match point {
        CommandEndPoint::ToPosition(position) => path_position(position, rect),
        CommandEndPoint::ByCoordinate(by) => (
            current.0 + by.x.px(rect.width),
            current.1 + by.y.px(rect.height),
        ),
    }
}

fn path_control<L: PathLength>(
    point: &ControlPoint<PathPosition<L>, L>,
    rect: PhysicalRect,
    current: (f64, f64),
    end: (f64, f64),
) -> (f64, f64) {
    match point {
        ControlPoint::Absolute(position) => path_position(position, rect),
        ControlPoint::Relative(relative) => {
            let base = match relative.reference {
                ControlReference::Start => current,
                ControlReference::End => end,
                ControlReference::Origin => (f64::from(rect.x), f64::from(rect.y)),
            };
            (
                base.0 + relative.coord.x.px(rect.width),
                base.1 + relative.coord.y.px(rect.height),
            )
        }
    }
}

fn path_axis<L: PathLength>(
    axis: &AxisEndPoint<L, L>,
    origin: f32,
    basis: f32,
    current: f64,
) -> f64 {
    match axis {
        AxisEndPoint::ToPosition(value) => f64::from(origin) + value.px(basis),
        AxisEndPoint::ByCoordinate(value) => current + value.px(basis),
    }
}

fn mirrored(control: (f64, f64), about: (f64, f64)) -> (f64, f64) {
    (2.0 * about.0 - control.0, 2.0 * about.1 - control.1)
}

fn quad_controls(
    start: (f64, f64),
    control: (f64, f64),
    end: (f64, f64),
) -> ((f64, f64), (f64, f64)) {
    let c1 = (
        start.0 + 2.0 * (control.0 - start.0) / 3.0,
        start.1 + 2.0 * (control.1 - start.1) / 3.0,
    );
    let c2 = (
        end.0 + 2.0 * (control.0 - end.0) / 3.0,
        end.1 + 2.0 * (control.1 - end.1) / 3.0,
    );
    (c1, c2)
}

/// The outline that the commands of `path()` or `shape()` draw in `rect`.
/// `abs_radii` keeps `path()`'s absolute-value rule for arc radii.
fn commands_to_clip<A, L: PathLength>(
    commands: &[GenericShapeCommand<A, L, PathPosition<L>, L>],
    fill: FillRule,
    rect: PhysicalRect,
    degrees: impl Fn(&A) -> f32,
    abs_radii: bool,
) -> Option<BezPath> {
    let mut out = BezPath::new();
    let mut current = (0.0, 0.0);
    let mut start = (0.0, 0.0);
    let mut last = LastCurve::None;
    for command in commands {
        let mut curve = LastCurve::None;
        match command {
            GenericShapeCommand::Move { point } => {
                current = path_endpoint(point, rect, current);
                start = current;
                out.move_to(current);
            }
            GenericShapeCommand::Line { point } => {
                current = path_endpoint(point, rect, current);
                out.line_to(current);
            }
            GenericShapeCommand::HLine { x } => {
                current.0 = path_axis(x, rect.x, rect.width, current.0);
                out.line_to(current);
            }
            GenericShapeCommand::VLine { y } => {
                current.1 = path_axis(y, rect.y, rect.height, current.1);
                out.line_to(current);
            }
            GenericShapeCommand::CubicCurve {
                point,
                control1,
                control2,
            } => {
                let end = path_endpoint(point, rect, current);
                let c1 = path_control(control1, rect, current, end);
                let c2 = path_control(control2, rect, current, end);
                out.curve_to(c1, c2, end);
                current = end;
                curve = LastCurve::Cubic(c2);
            }
            GenericShapeCommand::QuadCurve { point, control1 } => {
                let end = path_endpoint(point, rect, current);
                let control = path_control(control1, rect, current, end);
                let (c1, c2) = quad_controls(current, control, end);
                out.curve_to(c1, c2, end);
                current = end;
                curve = LastCurve::Quad(control);
            }
            GenericShapeCommand::SmoothCubic { point, control2 } => {
                let end = path_endpoint(point, rect, current);
                let c1 = match last {
                    LastCurve::Cubic(control) => mirrored(control, current),
                    _ => current,
                };
                let c2 = path_control(control2, rect, current, end);
                out.curve_to(c1, c2, end);
                current = end;
                curve = LastCurve::Cubic(c2);
            }
            GenericShapeCommand::SmoothQuad { point } => {
                let end = path_endpoint(point, rect, current);
                let control = match last {
                    LastCurve::Quad(control) => mirrored(control, current),
                    _ => current,
                };
                let (c1, c2) = quad_controls(current, control, end);
                out.curve_to(c1, c2, end);
                current = end;
                curve = LastCurve::Quad(control);
            }
            GenericShapeCommand::Arc {
                point,
                radii,
                arc_sweep,
                arc_size,
                rotate,
            } => {
                let end = path_endpoint(point, rect, current);
                let diagonal = ((rect.width * rect.width + rect.height * rect.height) * 0.5).sqrt();
                let rx = radii.rx.px(diagonal);
                let rx = if abs_radii { rx.abs() } else { rx };
                let ry = radii.ry.as_ref().map_or(rx, |ry| ry.px(diagonal));
                let ry = if abs_radii { ry.abs() } else { ry };
                append_svg_arc(
                    &mut out,
                    current,
                    end,
                    rx,
                    ry,
                    f64::from(degrees(rotate)).to_radians(),
                    matches!(arc_size, ArcSize::Large),
                    matches!(arc_sweep, ArcSweep::Cw),
                );
                current = end;
            }
            GenericShapeCommand::Close => {
                out.close_path();
                current = start;
            }
        }
        last = curve;
    }
    if fill == FillRule::Evenodd && !normalize_evenodd(&mut out) {
        return None;
    }
    (!out.elements().is_empty()).then_some(out)
}

fn path_shape_to_clip(
    path: &style::values::generics::basic_shape::Path,
    rect: PhysicalRect,
) -> Option<BezPath> {
    let normalized = path.path.normalize(true);
    commands_to_clip(normalized.commands(), path.fill, rect, |a| *a, true)
}

fn computed_shape_to_clip(shape: &ComputedShape, rect: PhysicalRect) -> Option<BezPath> {
    commands_to_clip(shape.commands(), shape.fill, rect, |a| a.degrees(), false)
}

enum LastCurve {
    None,
    Cubic((f64, f64)),
    Quad((f64, f64)),
}

/// A zero-area clip for degenerate basic shapes, so `clip-path` fails closed.
fn empty_clip(rect: PhysicalRect) -> ClipShape {
    ClipShape::Rect(PhysicalRect {
        x: rect.x,
        y: rect.y,
        width: 0.0,
        height: 0.0,
    })
}

fn shape_to_clip(shape: &BasicShape, rect: PhysicalRect) -> Option<ClipShape> {
    match shape {
        BasicShape::Rect(inset) => {
            let top = inset.rect.0.resolve(Length::new(rect.height)).px();
            let right = inset.rect.1.resolve(Length::new(rect.width)).px();
            let bottom = inset.rect.2.resolve(Length::new(rect.height)).px();
            let left = inset.rect.3.resolve(Length::new(rect.width)).px();
            let inner = PhysicalRect {
                x: rect.x + left,
                y: rect.y + top,
                width: (rect.width - left - right).max(0.0),
                height: (rect.height - top - bottom).max(0.0),
            };
            let w = Length::new(rect.width);
            let h = Length::new(rect.height);
            let radii = [
                corner_radius_from_lp(&inset.round.top_left, w, h),
                corner_radius_from_lp(&inset.round.top_right, w, h),
                corner_radius_from_lp(&inset.round.bottom_right, w, h),
                corner_radius_from_lp(&inset.round.bottom_left, w, h),
            ];
            if radii.iter().all(|r| r.is_zero()) {
                Some(ClipShape::Rect(inner))
            } else if radii.iter().all(|r| (r.rx - r.ry).abs() <= f32::EPSILON) {
                Some(ClipShape::RoundedRect {
                    rect: inner,
                    radii: radii.map(|r| r.rx.max(0.0)),
                })
            } else {
                Some(ClipShape::RoundedRectElliptical { rect: inner, radii })
            }
        }
        BasicShape::Circle(circle) => {
            let center = resolve_shape_center(&circle.position, rect);
            let reference = ((rect.width * rect.width + rect.height * rect.height) * 0.5).sqrt();
            let radius = resolve_shape_radius(&circle.radius, reference, center, rect);
            if radius <= 0.0 || !radius.is_finite() {
                return Some(empty_clip(rect));
            }
            Some(ClipShape::RoundedRect {
                rect: PhysicalRect {
                    x: center[0] - radius,
                    y: center[1] - radius,
                    width: radius * 2.0,
                    height: radius * 2.0,
                },
                radii: [radius; 4],
            })
        }
        BasicShape::Ellipse(ellipse) => {
            let center = resolve_shape_center(&ellipse.position, rect);
            let rx = resolve_ellipse_radius(&ellipse.semiaxis_x, rect.width, center, rect, true);
            let ry = resolve_ellipse_radius(&ellipse.semiaxis_y, rect.height, center, rect, false);
            if rx <= 0.0 || ry <= 0.0 || !rx.is_finite() || !ry.is_finite() {
                return Some(empty_clip(rect));
            }
            Some(ClipShape::RoundedRectElliptical {
                rect: PhysicalRect {
                    x: center[0] - rx,
                    y: center[1] - ry,
                    width: rx * 2.0,
                    height: ry * 2.0,
                },
                radii: [CornerRadius::new(rx, ry); 4],
            })
        }
        BasicShape::Polygon(polygon) => {
            if polygon.coordinates.len() < 3 {
                return Some(empty_clip(rect));
            }
            let mut path = BezPath::new();
            for (index, coord) in polygon.coordinates.iter().enumerate() {
                let x = rect.x + coord.0.resolve(Length::new(rect.width)).px();
                let y = rect.y + coord.1.resolve(Length::new(rect.height)).px();
                let point = Point::new(f64::from(x), f64::from(y));
                if index == 0 {
                    path.move_to(point);
                } else {
                    path.line_to(point);
                }
            }
            path.close_path();
            if polygon.fill == FillRule::Evenodd && !normalize_evenodd(&mut path) {
                return Some(empty_clip(rect));
            }
            Some(ClipShape::Path(path))
        }
        BasicShape::PathOrShape(function) => {
            let path = match function {
                PathOrShapeFunction::Path(path) => path_shape_to_clip(path, rect),
                PathOrShapeFunction::Shape(shape) => computed_shape_to_clip(shape, rect),
            };
            Some(match path {
                Some(path) => ClipShape::Path(path),
                None => empty_clip(rect),
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_clip_path(
    cv: &ComputedValues,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    margin_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
) -> Option<ClipShape> {
    match &cv.get_svg().clip_path {
        ClipPath::None | ClipPath::Url(_) => None,
        ClipPath::Box(box_kind) => {
            use style::values::generics::basic_shape::{ShapeBox, ShapeGeometryBox};
            let shape = match box_kind {
                ShapeGeometryBox::ShapeBox(ShapeBox::PaddingBox) => {
                    rounded_clip_shape(padding_rect, inset_radii(radii, border, padding, false))
                }
                ShapeGeometryBox::ShapeBox(ShapeBox::ContentBox) => {
                    rounded_clip_shape(content_rect, inset_radii(radii, border, padding, true))
                }
                ShapeGeometryBox::ShapeBox(ShapeBox::MarginBox) => {
                    rounded_clip_shape(margin_rect, [CornerRadius::ZERO; 4])
                }
                _ => rounded_clip_shape(border_rect, radii),
            };
            Some(shape)
        }
        ClipPath::Shape(shape, box_kind) => {
            let rect = geometry_box_rect(
                *box_kind,
                border_rect,
                padding_rect,
                content_rect,
                margin_rect,
            );
            shape_to_clip(shape, rect)
        }
    }
}

fn bake_transform_origin(matrix: [f64; 6], origin_x: f32, origin_y: f32) -> [f64; 6] {
    let ox = f64::from(origin_x);
    let oy = f64::from(origin_y);
    [
        matrix[0],
        matrix[1],
        matrix[2],
        matrix[3],
        matrix[4] + ox * (1.0 - matrix[0]) - matrix[2] * oy,
        matrix[5] + oy * (1.0 - matrix[3]) - matrix[1] * ox,
    ]
}

fn filter_layer_bounds(
    view: LayoutView,
    piece: Piece,
    abs_origin: wave_layout::geometry::PhysicalPoint,
    border_rect: PhysicalRect,
) -> Option<PhysicalRect> {
    let Rounded(border_box) = view.border_box(piece)?;
    let ink = view.ink_overflow(piece)?;
    let border_local = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: border_box.width,
        height: border_box.height,
    };
    if ink == border_local {
        return None;
    }
    let ink_abs = PhysicalRect {
        x: abs_origin.x + ink.x,
        y: abs_origin.y + ink.y,
        width: ink.width,
        height: ink.height,
    };
    Some(union_rect(border_rect, ink_abs))
}

#[allow(clippy::too_many_arguments)]
fn build_effect_spec(
    cv: &ComputedValues,
    doc: &Document,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    margin_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    transform: Option<[f64; 6]>,
    filter_bounds: Option<PhysicalRect>,
) -> EffectLayerSpec {
    EffectLayerSpec {
        opacity: cv.get_effects().opacity.clamp(0.0, 1.0),
        blend_mode: blend_mode(cv),
        filters: extract_filters(cv, doc),
        backdrop_filters: extract_backdrop_filters(cv, doc),
        clip_path: extract_clip_path(
            cv,
            border_rect,
            padding_rect,
            content_rect,
            margin_rect,
            radii,
            border,
            padding,
        ),
        isolation: matches!(cv.get_box().isolation, Isolation::Isolate)
            || cv
                .get_box()
                .will_change
                .bits
                .intersects(WillChangeBits::BACKDROP_ROOT),
        transform,
        border_rect,
        border_radii: radii.map(|r| r.rx.max(r.ry).max(0.0)),
        filter_bounds,
    }
}

/// Extract group effects for a fragment's stacking-context layer.
pub fn extract_effect_spec(
    cv: &ComputedValues,
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    abs_origin: wave_layout::geometry::PhysicalPoint,
) -> EffectLayerSpec {
    let Some(Rounded(border_box)) = view.border_box(piece) else {
        return EffectLayerSpec::default();
    };
    let border_rect = PhysicalRect {
        x: abs_origin.x,
        y: abs_origin.y,
        width: border_box.width,
        height: border_box.height,
    }
    .pixel_snapped();
    let Some(edges) = view.edges(piece) else {
        return EffectLayerSpec::default();
    };
    let (border, padding) = (edges.border, edges.padding);
    let padding_rect = PhysicalRect {
        x: border_rect.x + border.left,
        y: border_rect.y + border.top,
        width: (border_rect.width - border.left - border.right).max(0.0),
        height: (border_rect.height - border.top - border.bottom).max(0.0),
    };
    let content_rect = PhysicalRect {
        x: padding_rect.x + padding.left,
        y: padding_rect.y + padding.top,
        width: (padding_rect.width - padding.left - padding.right).max(0.0),
        height: (padding_rect.height - padding.top - padding.bottom).max(0.0),
    };
    let Some(margin) = view.margin(piece) else {
        return EffectLayerSpec::default();
    };
    let margin_rect = PhysicalRect {
        x: border_rect.x - margin.left,
        y: border_rect.y - margin.top,
        width: border_rect.width + margin.left + margin.right,
        height: border_rect.height + margin.top + margin.bottom,
    };
    let transform = view.transform(piece).map(|m| {
        let matrix = m.map(f64::from);
        let pct = view.transform_origin_pct(piece);
        let ox = abs_origin.x + pct[0] * border_box.width;
        let oy = abs_origin.y + pct[1] * border_box.height;
        bake_transform_origin(matrix, ox, oy)
    });
    let radii = border_radii(cv, border_rect);
    let explicit_clip =
        view.clips_overflow(piece) || !matches!(cv.get_svg().clip_path, ClipPath::None);
    let filter_bounds = if explicit_clip {
        filter_layer_bounds(view, piece, abs_origin, border_rect)
    } else {
        None
    };
    build_effect_spec(
        cv,
        doc,
        border_rect,
        padding_rect,
        content_rect,
        margin_rect,
        radii,
        border,
        padding,
        transform,
        filter_bounds,
    )
}

fn computed_margin_edges(cv: &ComputedValues, basis: f32) -> PhysicalEdges {
    let margin = cv.get_margin();
    let resolve = |value: &Margin| match value {
        Margin::LengthPercentage(lp) => lp.resolve(Length::new(basis.max(0.0))).px().max(0.0),
        _ => 0.0,
    };
    PhysicalEdges {
        top: resolve(&margin.margin_top),
        right: resolve(&margin.margin_right),
        bottom: resolve(&margin.margin_bottom),
        left: resolve(&margin.margin_left),
    }
}

/// Extract group effects for an inline element using its decoration bounds.
pub fn extract_inline_effect_spec(
    cv: &ComputedValues,
    doc: &Document,
    border_rect: PhysicalRect,
) -> EffectLayerSpec {
    let radii = border_radii(cv, border_rect);
    let border = computed_border_widths(cv);
    let padding = PhysicalEdges::default();
    let margin = computed_margin_edges(cv, border_rect.width);
    let margin_rect = PhysicalRect {
        x: border_rect.x - margin.left,
        y: border_rect.y - margin.top,
        width: border_rect.width + margin.left + margin.right,
        height: border_rect.height + margin.top + margin.bottom,
    };
    let mut spec = build_effect_spec(
        cv,
        doc,
        border_rect,
        border_rect,
        border_rect,
        margin_rect,
        radii,
        border,
        padding,
        None,
        None,
    );
    spec.opacity = 1.0;
    spec
}

/// Extract group effects for an element anchored to an explicit border box.
pub fn extract_effect_spec_with_border_rect(
    cv: &ComputedValues,
    doc: &Document,
    border_rect: PhysicalRect,
) -> EffectLayerSpec {
    let radii = border_radii(cv, border_rect);
    let border = computed_border_widths(cv);
    let padding = PhysicalEdges::default();
    build_effect_spec(
        cv,
        doc,
        border_rect,
        border_rect,
        border_rect,
        border_rect,
        radii,
        border,
        padding,
        None,
        None,
    )
}

/// Whether a transform matrix is singular or non-finite.
pub fn transform_is_singular(matrix: [f64; 6]) -> bool {
    let det = matrix[0] * matrix[3] - matrix[1] * matrix[2];
    !det.is_finite() || det == 0.0
}

fn normalize_stops(raw: Vec<(Option<f32>, Rgba8)>) -> Vec<GradientStop> {
    if raw.is_empty() {
        return Vec::new();
    }
    let mut raw = raw;
    if raw.len() > MAX_GRADIENT_STOPS {
        raw.truncate(MAX_GRADIENT_STOPS);
    }
    let len = raw.len();
    if raw[0].0.is_none() {
        raw[0].0 = Some(0.0);
    }
    if raw[len - 1].0.is_none() {
        raw[len - 1].0 = Some(1.0);
    }
    let mut index = 0;
    while index < len {
        if raw[index].0.is_some() {
            index += 1;
            continue;
        }
        let start = index - 1;
        let mut end = index;
        while end < len && raw[end].0.is_none() {
            end += 1;
        }
        let start_pos = raw[start].0.unwrap_or(0.0);
        let end_pos = raw[end].0.unwrap_or(1.0);
        let count = end - start;
        for step in 1..count {
            let fraction = step as f32 / count as f32;
            raw[start + step].0 = Some(start_pos + (end_pos - start_pos) * fraction);
        }
        index = end;
    }
    let mut max = f32::NEG_INFINITY;
    raw.into_iter()
        .map(|(position, color)| {
            let raw_offset = position.unwrap_or(0.0);
            let fallback = if max.is_finite() { max } else { 0.0 };
            let candidate = if raw_offset.is_finite() {
                raw_offset
            } else {
                fallback
            };
            let offset = candidate.max(max);
            max = offset;
            GradientStop { offset, color }
        })
        .collect()
}

pub(crate) fn resolve_position_lp(lp: &LengthPercentage, basis: f32) -> f32 {
    let basis = if basis.is_finite() { basis } else { 0.0 };
    let value = lp.resolve(Length::new(basis)).px();
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

fn resolve_size_component(
    value: &GenericLengthPercentageOrAuto<NonNegativeLengthPercentage>,
    basis: f32,
) -> Option<f32> {
    match value {
        GenericLengthPercentageOrAuto::LengthPercentage(lp) => {
            let resolved = lp.0.resolve(Length::new(basis.max(0.0))).px();
            resolved.is_finite().then_some(resolved.max(0.0))
        }
        GenericLengthPercentageOrAuto::Auto => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum IntrinsicSize {
    Size([f32; 2]),
    Ratio(f32),
    Width(f32),
    Height(f32),
    None,
}

impl IntrinsicSize {
    fn from_provider(width: f32, height: f32) -> Self {
        if width > 0.0 && height > 0.0 {
            Self::Size([width, height])
        } else if width < 0.0 {
            Self::Ratio(-width)
        } else if width > 0.0 {
            Self::Width(width)
        } else if height > 0.0 {
            Self::Height(height)
        } else {
            Self::None
        }
    }

    fn ratio(self) -> Option<f32> {
        match self {
            Self::Size([width, height]) if width > 0.0 && height > 0.0 => Some(width / height),
            Self::Ratio(ratio) if ratio > 0.0 => Some(ratio),
            _ => None,
        }
    }

    fn auto(self, area: [f32; 2]) -> [f32; 2] {
        match self {
            Self::Size([width, height]) if width > 0.0 && height > 0.0 => [width, height],
            Self::Width(width) if width > 0.0 => [width, area[1]],
            Self::Height(height) if height > 0.0 => [area[0], height],
            Self::Ratio(ratio) if ratio > 0.0 => {
                if area[0] <= 0.0 || area[1] <= 0.0 {
                    [0.0, 0.0]
                } else if area[0] / area[1] > ratio {
                    [area[1] * ratio, area[1]]
                } else {
                    [area[0], area[0] / ratio]
                }
            }
            _ => area,
        }
    }

    fn cover_or_contain(self, area: [f32; 2], cover: bool) -> [f32; 2] {
        let Some(ratio) = self.ratio() else {
            return area;
        };
        if area[0] <= 0.0 && area[1] <= 0.0 {
            return [0.0, 0.0];
        }
        if !cover {
            if area[0] <= 0.0 || area[1] <= 0.0 {
                return [0.0, 0.0];
            }
            return if area[0] / area[1] > ratio {
                [area[1] * ratio, area[1]]
            } else {
                [area[0], area[0] / ratio]
            };
        }
        if area[1] <= 0.0 {
            return [area[0], area[0] / ratio];
        }
        if area[0] <= 0.0 {
            return [area[1] * ratio, area[1]];
        }
        if area[0] / area[1] > ratio {
            [area[0], area[0] / ratio]
        } else {
            [area[1] * ratio, area[1]]
        }
    }

    fn explicit_auto_axis(self, given: f32, horizontal: bool, area: [f32; 2]) -> f32 {
        match self {
            Self::Size([width, height]) if width > 0.0 && height > 0.0 => {
                if horizontal {
                    given * (height / width)
                } else {
                    given * (width / height)
                }
            }
            Self::Ratio(ratio) if ratio > 0.0 => {
                if horizontal {
                    given / ratio
                } else {
                    given * ratio
                }
            }
            Self::Height(height) if horizontal && height > 0.0 => height,
            Self::Width(width) if !horizontal && width > 0.0 => width,
            _ => {
                if horizontal {
                    area[1]
                } else {
                    area[0]
                }
            }
        }
    }
}

pub(crate) struct LayerGeometry {
    pub(crate) paint_rect: PhysicalRect,
    pub(crate) tile_size: [f32; 2],
    pub(crate) tile_position: [f32; 2],
    pub(crate) repeat: [bool; 2],
    pub(crate) clip: ClipShape,
    pub(crate) clip_rect: PhysicalRect,
}

/// Resolve one layer's geometry. Masks pass round corner shapes, no viewport and a border-box
/// origin; backgrounds pass the element's corner shapes and a padding-box origin.
#[allow(clippy::too_many_arguments)]
pub(crate) fn layer_geometry(
    lists: &LayerLists<'_>,
    index: usize,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    shapes: [CornerShape; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    natural: IntrinsicSize,
    fixed_viewport: Option<PhysicalRect>,
    default_origin: BackgroundOrigin,
) -> LayerGeometry {
    let clip_kind = nth_layer(lists.clip, index)
        .copied()
        .unwrap_or(BackgroundClip::BorderBox);
    let origin_kind = nth_layer(lists.origin, index)
        .copied()
        .unwrap_or(default_origin);
    let element_origin_rect = match origin_kind {
        BackgroundOrigin::BorderBox => border_rect,
        BackgroundOrigin::PaddingBox => padding_rect,
        BackgroundOrigin::ContentBox => content_rect,
    };
    let origin_rect = fixed_viewport.unwrap_or(element_origin_rect);
    let clip_rect = match clip_kind {
        BackgroundClip::BorderBox => border_rect,
        BackgroundClip::PaddingBox => padding_rect,
        BackgroundClip::ContentBox => content_rect,
        _ => border_rect,
    };
    let clip_radii = match clip_kind {
        BackgroundClip::BorderBox => radii,
        BackgroundClip::PaddingBox => inset_radii(radii, border, padding, false),
        BackgroundClip::ContentBox => inset_radii(radii, border, padding, true),
        _ => radii,
    };
    let clip = if shapes
        .iter()
        .any(|shape| !matches!(shape, CornerShape::Round))
        && radii.iter().any(|radius| !radius.is_zero())
    {
        let insets = match clip_kind {
            BackgroundClip::PaddingBox => border,
            BackgroundClip::ContentBox => add_edges(border, padding),
            _ => PhysicalEdges::default(),
        };
        ClipShape::Path(build_shaped_contour(border_rect, radii, shapes, insets))
    } else {
        rounded_clip_shape(clip_rect, clip_radii)
    };
    let size_kind = nth_layer(lists.size, index)
        .cloned()
        .unwrap_or_else(BackgroundSize::auto);
    let area = [origin_rect.width.max(0.0), origin_rect.height.max(0.0)];
    let (width, height) = match size_kind {
        BackgroundSize::ExplicitSize { width, height } => {
            let w = resolve_size_component(&width, origin_rect.width);
            let h = resolve_size_component(&height, origin_rect.height);
            match (w, h) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, natural.explicit_auto_axis(w, true, area)),
                (None, Some(h)) => (natural.explicit_auto_axis(h, false, area), h),
                (None, None) => {
                    let size = natural.auto(area);
                    (size[0], size[1])
                }
            }
        }
        BackgroundSize::Cover => {
            let size = natural.cover_or_contain(area, true);
            (size[0], size[1])
        }
        BackgroundSize::Contain => {
            let size = natural.cover_or_contain(area, false);
            (size[0], size[1])
        }
    };
    let width = if width.is_finite() {
        width.max(0.0)
    } else {
        0.0
    };
    let height = if height.is_finite() {
        height.max(0.0)
    } else {
        0.0
    };
    let pos_x = nth_layer(lists.position_x, index)
        .map_or(0.0, |lp| resolve_position_lp(lp, origin_rect.width - width));
    let pos_y = nth_layer(lists.position_y, index).map_or(0.0, |lp| {
        resolve_position_lp(lp, origin_rect.height - height)
    });
    let tile_position = [origin_rect.x + pos_x, origin_rect.y + pos_y];
    let repeat_kind = nth_layer(lists.repeat, index)
        .cloned()
        .unwrap_or_else(BackgroundRepeat::repeat);
    let repeat = [
        !matches!(
            repeat_kind.0,
            style::values::specified::background::BackgroundRepeatKeyword::NoRepeat
        ),
        !matches!(
            repeat_kind.1,
            style::values::specified::background::BackgroundRepeatKeyword::NoRepeat
        ),
    ];
    LayerGeometry {
        paint_rect: PhysicalRect {
            x: tile_position[0],
            y: tile_position[1],
            width,
            height,
        },
        tile_size: [width, height],
        tile_position,
        repeat,
        clip,
        clip_rect,
    }
}

fn add_edges(a: PhysicalEdges, b: PhysicalEdges) -> PhysicalEdges {
    PhysicalEdges {
        top: a.top + b.top,
        right: a.right + b.right,
        bottom: a.bottom + b.bottom,
        left: a.left + b.left,
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_data_url(payload: &str) -> Option<String> {
    let bytes = payload.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn skip_markup_special(xml: &str, start: usize) -> Option<usize> {
    let rest = &xml[start..];
    if rest.starts_with("<!--") {
        return rest[4..].find("-->").map(|offset| start + 4 + offset + 3);
    }
    if rest.starts_with("<![CDATA[") {
        return rest[9..].find("]]>").map(|offset| start + 9 + offset + 3);
    }
    None
}

fn svg_markup_work(xml: &str) -> u64 {
    let bytes = xml.as_bytes();
    let mut work = 1u64;
    let mut index = 0usize;
    let mut in_text = false;
    while index < bytes.len() {
        if bytes[index] != b'<' {
            if in_text {
                let ch = xml[index..].chars().next().unwrap_or('\0');
                if !ch.is_whitespace() {
                    work += 1;
                }
                index += ch.len_utf8();
            } else {
                index += 1;
            }
            continue;
        }
        if let Some(next) = skip_markup_special(xml, index) {
            index = next;
            continue;
        }
        let Some(end) = xml[index..].find('>').map(|offset| index + offset) else {
            break;
        };
        let tag = &xml[index + 1..end];
        index = end + 1;
        if tag.starts_with('!') || tag.starts_with('?') {
            continue;
        }
        if let Some(name) = tag.strip_prefix('/') {
            if name.trim_start().starts_with("text") {
                in_text = false;
            }
            continue;
        }
        let name = tag
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }
        work += 1;
        if name.eq_ignore_ascii_case("text") {
            work += 1;
            in_text = true;
        }
    }
    work
}

/// Estimate the per-tile paint work of a data-URL SVG when the provider has no count.
fn data_svg_work(url: &str) -> Option<u64> {
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let mime = meta.split(';').next().unwrap_or("");
    if !mime.eq_ignore_ascii_case("image/svg+xml") {
        return None;
    }
    if meta
        .split(';')
        .any(|part| part.eq_ignore_ascii_case("base64"))
    {
        return None;
    }
    Some(svg_markup_work(&decode_data_url(payload)?))
}

/// The per-layer lists of one property group, shared by backgrounds and masks.
pub(crate) struct LayerLists<'a> {
    pub(crate) images: &'a [Image],
    pub(crate) position_x: &'a [LengthPercentage],
    pub(crate) position_y: &'a [LengthPercentage],
    pub(crate) repeat: &'a [BackgroundRepeat],
    pub(crate) size: &'a [BackgroundSize],
    pub(crate) clip: &'a [BackgroundClip],
    pub(crate) origin: &'a [BackgroundOrigin],
}

pub(crate) fn nth_layer<T>(list: &[T], index: usize) -> Option<&T> {
    match list.len() {
        0 => None,
        1 => list.first(),
        len if index < len => list.get(index),
        len => list.get(index % len),
    }
}

fn background_lists(bg: &Background) -> LayerLists<'_> {
    LayerLists {
        images: &bg.background_image.0,
        position_x: &bg.background_position_x.0,
        position_y: &bg.background_position_y.0,
        repeat: &bg.background_repeat.0,
        size: &bg.background_size.0,
        clip: &bg.background_clip.0,
        origin: &bg.background_origin.0,
    }
}

pub(crate) fn gradient_stops_linear(
    items: &[GradientItem<Color, LengthPercentage>],
    current: &AbsoluteColor,
    line_length: f32,
) -> Vec<GradientStop> {
    let raw = items
        .iter()
        .filter_map(|item| match item {
            GradientItem::SimpleColorStop(color) => Some((None, resolve_color(color, current))),
            GradientItem::ComplexColorStop { color, position } => {
                let p = resolve_position_lp(position, line_length);
                let offset = if line_length > 0.0 {
                    p / line_length
                } else {
                    0.0
                };
                Some((Some(offset), resolve_color(color, current)))
            }
            GradientItem::InterpolationHint(_) => None,
        })
        .collect();
    normalize_stops(raw)
}

pub(crate) fn gradient_stops_conic(
    items: &[GradientItem<Color, style::values::computed::AngleOrPercentage>],
    current: &AbsoluteColor,
) -> Vec<GradientStop> {
    let raw = items
        .iter()
        .filter_map(|item| match item {
            GradientItem::SimpleColorStop(color) => Some((None, resolve_color(color, current))),
            GradientItem::ComplexColorStop { color, position } => {
                let offset = match position {
                    style::values::computed::AngleOrPercentage::Percentage(p) => p.0,
                    style::values::computed::AngleOrPercentage::Angle(a) => a.degrees() / 360.0,
                };
                Some((Some(offset), resolve_color(color, current)))
            }
            GradientItem::InterpolationHint(_) => None,
        })
        .collect();
    normalize_stops(raw)
}

pub(crate) fn line_direction_degrees(direction: LineDirection, width: f32, height: f32) -> f32 {
    match direction {
        LineDirection::Angle(angle) => angle.degrees(),
        LineDirection::Horizontal(HorizontalPositionKeyword::Left) => 270.0,
        LineDirection::Horizontal(HorizontalPositionKeyword::Right) => 90.0,
        LineDirection::Vertical(VerticalPositionKeyword::Top) => 0.0,
        LineDirection::Vertical(VerticalPositionKeyword::Bottom) => 180.0,
        LineDirection::Corner(x, y) => {
            let hx = if matches!(x, HorizontalPositionKeyword::Right) {
                1.0
            } else {
                -1.0
            };
            let vy = if matches!(y, VerticalPositionKeyword::Bottom) {
                1.0
            } else {
                -1.0
            };
            (hx * height)
                .atan2(-vy * width)
                .to_degrees()
                .rem_euclid(360.0)
        }
    }
}

pub(crate) fn extent_radii(
    extent: ShapeExtent,
    center: [f32; 2],
    rect: PhysicalRect,
    circle: bool,
) -> [f32; 2] {
    let cx = center[0] - rect.x;
    let cy = center[1] - rect.y;
    let left = cx.max(0.0);
    let right = (rect.width - cx).max(0.0);
    let top = cy.max(0.0);
    let bottom = (rect.height - cy).max(0.0);
    let near_x = left.min(right);
    let near_y = top.min(bottom);
    let far_x = left.max(right);
    let far_y = top.max(bottom);
    let sqrt2 = std::f32::consts::SQRT_2;
    match extent {
        ShapeExtent::ClosestSide | ShapeExtent::Contain => {
            if circle {
                let r = near_x.min(near_y);
                [r, r]
            } else {
                [near_x, near_y]
            }
        }
        ShapeExtent::FarthestSide | ShapeExtent::Cover => {
            if circle {
                let r = far_x.max(far_y);
                [r, r]
            } else {
                [far_x, far_y]
            }
        }
        ShapeExtent::ClosestCorner => {
            if circle {
                let r = near_x.hypot(near_y);
                [r, r]
            } else {
                [near_x * sqrt2, near_y * sqrt2]
            }
        }
        ShapeExtent::FarthestCorner => {
            if circle {
                let r = far_x.hypot(far_y);
                [r, r]
            } else {
                [far_x * sqrt2, far_y * sqrt2]
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_image_layer(
    image: &Image,
    lists: &LayerLists<'_>,
    index: usize,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    shapes: [CornerShape; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    current: &AbsoluteColor,
    provider: Option<&dyn PaintResourceProvider>,
    fixed_viewport: Option<PhysicalRect>,
) -> Option<BackgroundLayer> {
    let geometry = |natural: IntrinsicSize| {
        layer_geometry(
            lists,
            index,
            border_rect,
            padding_rect,
            content_rect,
            radii,
            shapes,
            border,
            padding,
            natural,
            fixed_viewport,
            BackgroundOrigin::PaddingBox,
        )
    };
    image_layer(image, node, current, provider, &geometry)
}

/// The image of a list marker, which fills `rect`. It is a background layer because both draw
/// any CSS image, while replaced content only draws the image that belongs to an element.
pub fn extract_marker_image_layer(
    item: &ComputedValues,
    node: NodeId,
    rect: PhysicalRect,
    current: &AbsoluteColor,
    provider: Option<&dyn PaintResourceProvider>,
) -> Option<BackgroundLayer> {
    let image = &item.get_list().list_style_image;
    image_layer_filling(image, Some(node), rect, current, provider)
}

/// Lower one computed gradient into a background layer that fills the layer's geometry.
pub(crate) fn gradient_layer(
    gradient: &style::values::computed::Gradient,
    geometry: &LayerGeometry,
    current: &AbsoluteColor,
) -> BackgroundLayer {
    let rect = geometry.paint_rect;
    let (repeat, clip) = (geometry.repeat, Some(geometry.clip.clone()));
    match gradient {
        style::values::computed::Gradient::Linear {
            direction,
            items,
            flags,
            color_interpolation_method,
            ..
        } => {
            let angle_deg = line_direction_degrees(*direction, rect.width, rect.height);
            let (start, end) = crate::backgrounds_text::linear_gradient_endpoints(rect, angle_deg);
            let length = (end[0] - start[0]).hypot(end[1] - start[1]);
            BackgroundLayer::LinearGradient {
                rect,
                angle_deg,
                stops: gradient_stops_linear(items, current, length),
                space: gradient_space(color_interpolation_method.space),
                repeating: flags.contains(GradientFlags::REPEATING),
                repeat,
                clip,
            }
        }
        style::values::computed::Gradient::Radial {
            shape,
            position,
            items,
            flags,
            color_interpolation_method,
            ..
        } => {
            let center = [
                rect.x + resolve_position_lp(&position.horizontal, rect.width),
                rect.y + resolve_position_lp(&position.vertical, rect.height),
            ];
            let [rx, ry] = match shape {
                EndingShape::Circle(Circle::Radius(radius)) => {
                    let r = radius.0.px().max(0.0);
                    [r, r]
                }
                EndingShape::Circle(Circle::Extent(extent)) => {
                    extent_radii(*extent, center, rect, true)
                }
                EndingShape::Ellipse(Ellipse::Radii(rx, ry)) => [
                    rx.0.resolve(Length::new(rect.width)).px().max(0.0),
                    ry.0.resolve(Length::new(rect.height)).px().max(0.0),
                ],
                EndingShape::Ellipse(Ellipse::Extent(extent)) => {
                    extent_radii(*extent, center, rect, false)
                }
            };
            BackgroundLayer::RadialGradient {
                rect,
                center,
                radii: [rx, ry],
                stops: gradient_stops_linear(items, current, rx),
                space: gradient_space(color_interpolation_method.space),
                repeating: flags.contains(GradientFlags::REPEATING),
                repeat,
                clip,
            }
        }
        style::values::computed::Gradient::Conic {
            angle,
            position,
            items,
            flags,
            color_interpolation_method,
            ..
        } => {
            let center = [
                rect.x + resolve_position_lp(&position.horizontal, rect.width),
                rect.y + resolve_position_lp(&position.vertical, rect.height),
            ];
            BackgroundLayer::ConicGradient {
                rect,
                center,
                angle_deg: angle.degrees(),
                stops: gradient_stops_conic(items, current),
                space: gradient_space(color_interpolation_method.space),
                repeating: flags.contains(GradientFlags::REPEATING),
                repeat,
                clip,
            }
        }
    }
}

#[inline(never)]
fn image_layer(
    image: &Image,
    node: Option<NodeId>,
    current: &AbsoluteColor,
    provider: Option<&dyn PaintResourceProvider>,
    geometry: &dyn Fn(IntrinsicSize) -> LayerGeometry,
) -> Option<BackgroundLayer> {
    match image {
        Image::None => None,
        Image::Url(url) => {
            let url_str = url.url().map(|u| u.as_str()).unwrap_or("");
            let (hash, natural_width, natural_height) =
                provider.and_then(|p| node.and_then(|n| p.background_image(n, url_str)))?;
            let work = provider
                .and_then(|p| node.and_then(|n| p.background_image_work(n, url_str)))
                .or_else(|| data_svg_work(url_str));
            let g = geometry(IntrinsicSize::from_provider(natural_width, natural_height));
            if g.tile_size[0] <= 0.0 || g.tile_size[1] <= 0.0 {
                return None;
            }
            Some(BackgroundLayer::TiledImage {
                image_hash: hash,
                tile_size: wave_layout::geometry::PhysicalSize {
                    width: g.tile_size[0],
                    height: g.tile_size[1],
                },
                tile_position: wave_layout::geometry::PhysicalPoint {
                    x: g.tile_position[0],
                    y: g.tile_position[1],
                },
                repeat_x: g.repeat[0],
                repeat_y: g.repeat[1],
                clip: Some(g.clip),
                work,
            })
        }
        Image::Gradient(gradient) => {
            let g = geometry(IntrinsicSize::None);
            if g.tile_size[0] <= 0.0 || g.tile_size[1] <= 0.0 {
                return None;
            }
            Some(gradient_layer(gradient, &g, current))
        }
        Image::Image(color) => Some(BackgroundLayer::Solid {
            color: resolve_color(color, current),
            clip: None,
        }),
        _ => None,
    }
}

/// Extract a CSS image as one layer that fills `rect`, for a border-image source.
pub(crate) fn image_layer_filling(
    image: &Image,
    node: Option<NodeId>,
    rect: PhysicalRect,
    current: &AbsoluteColor,
    provider: Option<&dyn PaintResourceProvider>,
) -> Option<BackgroundLayer> {
    image_layer(image, node, current, provider, &|_| LayerGeometry {
        paint_rect: rect,
        tile_size: [rect.width, rect.height],
        tile_position: [rect.x, rect.y],
        repeat: [false, false],
        clip: ClipShape::Rect(rect),
        clip_rect: rect,
    })
}

/// Extract all computed background layers bottom-to-top for a box.
#[allow(clippy::too_many_arguments)]
pub fn extract_background_layers(
    cv: &ComputedValues,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
) -> Vec<BackgroundLayer> {
    extract_background_layers_with_viewport(
        cv,
        node,
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
        provider,
        None,
    )
}

/// Extract background layers with a viewport rect for fixed-attachment layers.
#[allow(clippy::too_many_arguments)]
pub fn extract_background_layers_with_viewport(
    cv: &ComputedValues,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
    viewport_rect: Option<PhysicalRect>,
) -> Vec<BackgroundLayer> {
    extract_background_layers_inner(
        cv,
        node,
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
        provider,
        viewport_rect,
        false,
    )
}

/// Extract only the background layers whose `background-clip` is `text`.
#[allow(clippy::too_many_arguments)]
pub fn extract_background_clip_text_layers(
    cv: &ComputedValues,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
    viewport_rect: Option<PhysicalRect>,
) -> Vec<BackgroundLayer> {
    extract_background_layers_inner(
        cv,
        node,
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
        provider,
        viewport_rect,
        true,
    )
}

/// The solid background-color layer of a box, or None when the color is transparent.
#[allow(clippy::too_many_arguments)]
pub(crate) fn solid_background_layer(
    cv: &ComputedValues,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
) -> Option<BackgroundLayer> {
    let bg = cv.get_background();
    let solid = resolve_color_in(cv, &bg.background_color);
    if solid.is_transparent() {
        return None;
    }
    let solid_clip = bg
        .background_clip
        .0
        .last()
        .copied()
        .unwrap_or(BackgroundClip::BorderBox);
    let clip = match solid_clip {
        BackgroundClip::BorderBox | BackgroundClip::PaddingBox | BackgroundClip::ContentBox => {
            let (rect, inset_edges, include_padding) = match solid_clip {
                BackgroundClip::BorderBox => (border_rect, PhysicalEdges::default(), false),
                BackgroundClip::PaddingBox => (padding_rect, border, false),
                _ => (content_rect, add_edges(border, padding), true),
            };
            let shapes = if radii.iter().any(|r| !r.is_zero()) {
                border_corner_shapes(cv)
            } else {
                [CornerShape::Round; 4]
            };
            if shapes
                .iter()
                .any(|shape| !matches!(shape, CornerShape::Round))
            {
                Some(ClipShape::Path(build_shaped_contour(
                    border_rect,
                    radii,
                    shapes,
                    inset_edges,
                )))
            } else if matches!(solid_clip, BackgroundClip::BorderBox) {
                None
            } else {
                Some(rounded_clip_shape(
                    rect,
                    inset_radii(radii, border, padding, include_padding),
                ))
            }
        }
        _ => None,
    };
    Some(BackgroundLayer::Solid { color: solid, clip })
}

#[allow(clippy::too_many_arguments)]
fn extract_background_layers_inner(
    cv: &ComputedValues,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
    viewport_rect: Option<PhysicalRect>,
    text_clip: bool,
) -> Vec<BackgroundLayer> {
    let bg = cv.get_background();
    let solid_clip = bg
        .background_clip
        .0
        .last()
        .copied()
        .unwrap_or(BackgroundClip::BorderBox);
    let solid_layer = if matches!(solid_clip, BackgroundClip::Text) == text_clip {
        solid_background_layer(
            cv,
            border_rect,
            padding_rect,
            content_rect,
            radii,
            border,
            padding,
        )
    } else {
        None
    };
    let images: &[Image] = &bg.background_image.0;
    let plain_images = match images {
        [] => true,
        [image] => matches!(image, Image::None),
        _ => false,
    };
    if plain_images {
        return solid_layer.into_iter().collect();
    }
    let lists = background_lists(bg);
    let shapes = border_corner_shapes(cv);
    let current = current_color(cv);
    let mut layers: Vec<BackgroundLayer> = solid_layer.into_iter().collect();
    let cap = crate::DEFAULT_MAX_LAYERS as usize;
    for index in (0..lists.images.len().min(cap)).rev() {
        let image = &lists.images[index];
        if matches!(image, Image::None) {
            continue;
        }
        let clip_kind = nth_layer(lists.clip, index)
            .copied()
            .unwrap_or(BackgroundClip::BorderBox);
        if matches!(clip_kind, BackgroundClip::Text) != text_clip {
            continue;
        }
        let fixed = attachment_fixed(&bg.background_attachment.0, index);
        let fixed_viewport = if fixed { viewport_rect } else { None };
        if let Some(layer) = extract_image_layer(
            image,
            &lists,
            index,
            node,
            border_rect,
            padding_rect,
            content_rect,
            radii,
            shapes,
            border,
            padding,
            &current,
            provider,
            fixed_viewport,
        ) {
            layers.push(layer);
        }
    }
    layers
}

/// Extract a text-decoration spec for one element, if it declares decoration lines.
pub fn extract_text_decoration(cv: &ComputedValues, font_size: f32) -> Option<TextDecorationSpec> {
    let line = cv.get_text().text_decoration_line;
    let mut flags = 0u8;
    if line.contains(TextDecorationLine::UNDERLINE) {
        flags |= TextDecorationFlags::UNDERLINE;
    }
    if line.contains(TextDecorationLine::OVERLINE) {
        flags |= TextDecorationFlags::OVERLINE;
    }
    if line.contains(TextDecorationLine::LINE_THROUGH) {
        flags |= TextDecorationFlags::LINE_THROUGH;
    }
    if flags == 0 {
        return None;
    }
    let current = current_color(cv);
    let color = resolve_color(&cv.get_text().text_decoration_color, &current);
    let thickness = match &cv.get_text().text_decoration_thickness {
        style::values::generics::text::GenericTextDecorationLength::LengthPercentage(lp) => {
            lp.resolve(Length::new(font_size.max(0.0))).px().max(1.0)
        }
        _ => (font_size * 0.1).max(1.0),
    };
    Some(TextDecorationSpec {
        flags,
        color,
        thickness,
    })
}

/// Extract computed text-shadow list for one element.
pub fn extract_text_shadows(cv: &ComputedValues) -> Vec<TextShadowSpec> {
    let shadows = &cv.get_inherited_text().text_shadow.0;
    if shadows.is_empty() {
        return Vec::new();
    }
    let current = current_color(cv);
    let max = crate::DEFAULT_MAX_LAYERS as usize;
    shadows
        .iter()
        .take(max)
        .map(|shadow| TextShadowSpec {
            dx: shadow.horizontal.px(),
            dy: shadow.vertical.px(),
            blur: shadow.blur.0.px(),
            color: resolve_color(&shadow.color, &current),
        })
        .collect()
}

/// Extract `object-position` as horizontal and vertical length-percentage pairs.
pub fn extract_object_position(cv: &ComputedValues) -> [LengthPercentage; 2] {
    let position = &cv.get_position().object_position;
    [position.horizontal.clone(), position.vertical.clone()]
}

/// Whether the background layer at `index` uses fixed attachment.
pub fn background_attachment_fixed(cv: &ComputedValues, index: usize) -> bool {
    attachment_fixed(&cv.get_background().background_attachment.0, index)
}

fn attachment_fixed(attachments: &[ImageLayerAttachment], index: usize) -> bool {
    nth_layer(attachments, index).is_some_and(|attachment| {
        matches!(
            attachment,
            style::values::computed::ImageLayerAttachment::Fixed
        )
    })
}

/// Extract `object-fit` from computed style.
pub fn object_fit(cv: &ComputedValues) -> crate::effects_replaced::ObjectFit {
    use crate::effects_replaced::ObjectFit as Fit;
    match cv.get_position().object_fit {
        ObjectFit::Fill => Fit::Fill,
        ObjectFit::Contain => Fit::Contain,
        ObjectFit::Cover => Fit::Cover,
        ObjectFit::None => Fit::None,
        ObjectFit::ScaleDown => Fit::ScaleDown,
        ObjectFit::CoverScaleDown => Fit::Cover,
    }
}

/// Extract the computed `accent-color` or fall back to a visible accent.
pub fn accent_color(cv: &ComputedValues) -> Rgba8 {
    let current = current_color(cv);
    match &cv.get_inherited_ui().accent_color {
        ColorOrAuto::Color(color) => resolve_color(color, &current),
        ColorOrAuto::Auto => Rgba8::new(0, 95, 204, 255),
    }
}

/// Extract the computed `caret-color`, falling back to `currentColor` for `auto`.
pub fn caret_color(cv: &ComputedValues) -> Rgba8 {
    let current = current_color(cv);
    match &cv.get_inherited_ui().caret_color.0 {
        ColorOrAuto::Color(color) => resolve_color(color, &current),
        ColorOrAuto::Auto => absolute_to_rgba8(&current),
    }
}

/// Extract computed `(font_size, line_height)` in CSS pixels for form controls.
pub fn form_control_metrics(cv: &ComputedValues) -> (f32, f32) {
    use style::values::computed::LineHeight;
    let font = cv.get_font();
    let raw_size = font.font_size.used_size.0.px();
    let font_size = if raw_size.is_finite() && raw_size > 0.0 {
        raw_size
    } else {
        16.0
    };
    let line_height = match font.line_height {
        LineHeight::Normal => font_size * 1.2,
        LineHeight::Number(number) => (font_size * number.0).max(1.0),
        LineHeight::Length(length) => length.px().max(1.0),
    };
    (
        wave_layout::style_extract::used_font_size(font_size),
        line_height,
    )
}

/// Return `(clip_x, clip_y)` indicating whether CSS `overflow` clips each axis.
pub fn overflow_clips_axes(cv: &ComputedValues) -> (bool, bool) {
    use style::values::computed::Overflow;
    (
        *cv.get_overflow_x() != Overflow::Visible,
        *cv.get_overflow_y() != Overflow::Visible,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backgrounds_text::BackgroundLayer;
    use crate::borders_shadows::CornerRadius;
    use crate::ClipShape;
    use wave_dom::{Document, NodeId};

    fn style_of(css: &str) -> (Document, NodeId) {
        let html = format!(
            "<!doctype html><html><head><style>#t{{{css}}}</style></head><body><div id='t'></div></body></html>"
        );
        let mut doc = Document::from_html(&html);
        doc.resolve_styles();
        let node = doc
            .query_selector(doc.root(), "#t")
            .expect("selector")
            .expect("node");
        (doc, node)
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-3,
            "expected {expected}, got {actual}"
        );
    }

    fn layers_for(css: &str, rect: PhysicalRect) -> Vec<BackgroundLayer> {
        let (doc, node) = style_of(css);
        doc.with_computed_style(node, |cv| {
            let radii = border_radii(cv, rect);
            let border = computed_border_widths(cv);
            let padding = PhysicalEdges::default();
            extract_background_layers(
                cv,
                Some(node),
                rect,
                rect,
                rect,
                radii,
                border,
                padding,
                None,
            )
        })
        .expect("computed style")
    }

    #[test]
    fn background_position_percentages_use_free_space_basis() {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let layers = layers_for(
            "background-image: linear-gradient(red, blue); background-size: 20px 20px; \
             background-position: 50% 50%; background-repeat: no-repeat",
            rect,
        );
        let BackgroundLayer::LinearGradient {
            rect: layer_rect, ..
        } = &layers[0]
        else {
            panic!("expected linear gradient");
        };
        assert_close(layer_rect.x, 40.0);
        assert_close(layer_rect.y, 40.0);
        assert_close(layer_rect.width, 20.0);
        assert_close(layer_rect.height, 20.0);
    }

    #[test]
    fn corner_linear_gradient_angles_use_css_perpendicular_direction() {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
        };
        let expected = 100.0_f32.atan2(200.0).to_degrees();
        let cases = [
            ("to top right", expected),
            ("to bottom right", 180.0 - expected),
            ("to bottom left", 180.0 + expected),
            ("to top left", 360.0 - expected),
        ];
        for (direction, angle) in cases {
            let css = format!("background-image: linear-gradient({direction}, red, blue)");
            let layers = layers_for(&css, rect);
            let BackgroundLayer::LinearGradient { angle_deg, .. } = &layers[0] else {
                panic!("expected linear gradient for {direction}");
            };
            assert_close(*angle_deg, angle);
        }
    }

    #[test]
    fn repeating_gradients_and_background_repeat_flags_are_extracted() {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let layers = layers_for(
            "background-image: repeating-linear-gradient(red 0px, blue 20px); \
             background-size: 20px 20px; background-repeat: no-repeat",
            rect,
        );
        let BackgroundLayer::LinearGradient {
            repeating, repeat, ..
        } = &layers[0]
        else {
            panic!("expected linear gradient");
        };
        assert!(*repeating);
        assert_eq!(*repeat, [false, false]);
        let plain = layers_for("background-image: linear-gradient(red, blue)", rect);
        let BackgroundLayer::LinearGradient {
            repeating, repeat, ..
        } = &plain[0]
        else {
            panic!("expected linear gradient");
        };
        assert!(!*repeating);
        assert_eq!(*repeat, [true, true]);
        let radial = layers_for(
            "background-image: repeating-radial-gradient(red 0px, blue 20px)",
            rect,
        );
        let BackgroundLayer::RadialGradient { repeating, .. } = &radial[0] else {
            panic!("expected radial gradient");
        };
        assert!(*repeating);
        let conic = layers_for(
            "background-image: repeating-conic-gradient(red 0deg, blue 90deg)",
            rect,
        );
        let BackgroundLayer::ConicGradient { repeating, .. } = &conic[0] else {
            panic!("expected conic gradient");
        };
        assert!(*repeating);
    }

    #[test]
    fn elliptical_radial_gradient_extents_and_stop_ray() {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
        };
        let radii_of = |css: &str| -> [f32; 2] {
            let layers = layers_for(css, rect);
            let BackgroundLayer::RadialGradient { radii, .. } = &layers[0] else {
                panic!("expected radial gradient");
            };
            *radii
        };
        let sqrt2 = std::f32::consts::SQRT_2;
        let cases: [(&str, [f32; 2]); 8] = [
            ("ellipse farthest-side at 25% 50%", [150.0, 50.0]),
            ("ellipse closest-side at 25% 50%", [50.0, 50.0]),
            (
                "ellipse farthest-corner at 25% 50%",
                [150.0 * sqrt2, 50.0 * sqrt2],
            ),
            (
                "ellipse closest-corner at 25% 50%",
                [50.0 * sqrt2, 50.0 * sqrt2],
            ),
            ("circle farthest-side at 25% 50%", [150.0, 150.0]),
            ("circle closest-side at 25% 50%", [50.0, 50.0]),
            (
                "circle farthest-corner at 25% 50%",
                [150.0_f32.hypot(50.0); 2],
            ),
            (
                "circle closest-corner at 25% 50%",
                [50.0_f32.hypot(50.0); 2],
            ),
        ];
        for (shape, expected) in cases {
            let css = format!("background-image: radial-gradient({shape}, red, blue)");
            let radii = radii_of(&css);
            assert_close(radii[0], expected[0]);
            assert_close(radii[1], expected[1]);
        }
        let layers = layers_for(
            "background-image: radial-gradient(ellipse 50px 100px at center, red 25px, blue 50px)",
            rect,
        );
        let BackgroundLayer::RadialGradient { stops, .. } = &layers[0] else {
            panic!("expected radial gradient");
        };
        assert_eq!(stops.len(), 2);
        assert_close(stops[0].offset, 0.5);
        assert_close(stops[1].offset, 1.0);
    }

    #[test]
    fn solid_background_clip_uses_rounded_padding_and_content_clips() {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let (doc, node) = style_of(
            "background: red; border: 10px solid transparent; border-radius: 20px; \
             background-clip: padding-box",
        );
        let layers = doc
            .with_computed_style(node, |cv| {
                let radii = border_radii(cv, rect);
                let border = computed_border_widths(cv);
                let padding_rect = PhysicalRect {
                    x: 10.0,
                    y: 10.0,
                    width: 80.0,
                    height: 80.0,
                };
                extract_background_layers(
                    cv,
                    Some(node),
                    rect,
                    padding_rect,
                    padding_rect,
                    radii,
                    border,
                    PhysicalEdges::default(),
                    None,
                )
            })
            .expect("computed style");
        let BackgroundLayer::Solid {
            clip:
                Some(ClipShape::RoundedRect {
                    rect: clip_rect,
                    radii,
                }),
            ..
        } = &layers[0]
        else {
            panic!("expected rounded padding clip, got {:?}", layers[0]);
        };
        assert_close(clip_rect.x, 10.0);
        assert_close(clip_rect.width, 80.0);
        assert!(radii.iter().all(|r| (*r - 10.0).abs() < 1e-3));

        let (doc, node) = style_of(
            "background: red; border: 10px solid transparent; padding: 5px; \
             border-radius: 20px; background-clip: content-box",
        );
        let layers = doc
            .with_computed_style(node, |cv| {
                let radii = border_radii(cv, rect);
                let border = computed_border_widths(cv);
                let padding_edges = PhysicalEdges {
                    top: 5.0,
                    right: 5.0,
                    bottom: 5.0,
                    left: 5.0,
                };
                let content_rect = PhysicalRect {
                    x: 15.0,
                    y: 15.0,
                    width: 70.0,
                    height: 70.0,
                };
                extract_background_layers(
                    cv,
                    Some(node),
                    rect,
                    content_rect,
                    content_rect,
                    radii,
                    border,
                    padding_edges,
                    None,
                )
            })
            .expect("computed style");
        let BackgroundLayer::Solid {
            clip:
                Some(ClipShape::RoundedRect {
                    rect: clip_rect,
                    radii,
                }),
            ..
        } = &layers[0]
        else {
            panic!("expected rounded content clip, got {:?}", layers[0]);
        };
        assert_close(clip_rect.x, 15.0);
        assert_close(clip_rect.width, 70.0);
        assert!(radii.iter().all(|r| (*r - 5.0).abs() < 1e-3));
    }

    #[test]
    fn padding_clip_elliptical_radii_preserve_both_axes() {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let (doc, node) = style_of("border-radius: 20px / 10px; border: 2px solid black");
        let (elliptical, circular) = doc
            .with_computed_style(node, |cv| {
                (
                    padding_clip_elliptical_radii(cv, rect),
                    padding_clip_radii(cv, rect),
                )
            })
            .expect("computed style");
        assert_eq!(elliptical, [CornerRadius::new(18.0, 8.0); 4]);
        assert!(circular.iter().all(|r| (*r - 18.0).abs() < 1e-3));
    }

    #[test]
    fn blend_mode_maps_all_eight_extended_values() {
        let cases = [
            ("color-dodge", crate::BlendModeKind::ColorDodge),
            ("color-burn", crate::BlendModeKind::ColorBurn),
            ("hard-light", crate::BlendModeKind::HardLight),
            ("soft-light", crate::BlendModeKind::SoftLight),
            ("hue", crate::BlendModeKind::Hue),
            ("saturation", crate::BlendModeKind::Saturation),
            ("color", crate::BlendModeKind::Color),
            ("luminosity", crate::BlendModeKind::Luminosity),
        ];
        for (keyword, expected) in cases {
            let (doc, node) = style_of(&format!("mix-blend-mode: {keyword}"));
            let mode = doc
                .with_computed_style(node, blend_mode)
                .expect("computed style");
            assert_eq!(mode, expected, "{keyword}");
        }
    }

    #[test]
    fn object_position_and_background_attachment_are_extracted() {
        let (doc, node) = style_of("object-position: 25% 75%; background-attachment: fixed");
        let (position, fixed) = doc
            .with_computed_style(node, |cv| {
                (
                    extract_object_position(cv),
                    background_attachment_fixed(cv, 0),
                )
            })
            .expect("computed style");
        assert_close(position[0].resolve(Length::new(100.0)).px(), 25.0);
        assert_close(position[1].resolve(Length::new(100.0)).px(), 75.0);
        assert!(fixed);
        let (doc, node) = style_of("background-attachment: scroll");
        let fixed = doc
            .with_computed_style(node, |cv| background_attachment_fixed(cv, 0))
            .expect("computed style");
        assert!(!fixed);
        let (doc, node) = style_of(
            "background-image: linear-gradient(red, blue), linear-gradient(blue, red); \
             background-attachment: fixed, scroll",
        );
        let flags = doc
            .with_computed_style(node, |cv| {
                (
                    background_attachment_fixed(cv, 0),
                    background_attachment_fixed(cv, 1),
                )
            })
            .expect("computed style");
        assert_eq!(flags, (true, false));
    }

    #[test]
    fn normalize_stops_preserves_out_of_range_offsets_and_caps_count() {
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let stops = normalize_stops(vec![(Some(0.0), red), (Some(2.0), blue)]);
        assert_eq!(stops.len(), 2);
        assert_close(stops[0].offset, 0.0);
        assert_close(stops[1].offset, 2.0);
        let negative = normalize_stops(vec![(Some(-0.5), red), (Some(0.5), blue)]);
        assert_close(negative[0].offset, -0.5);
        assert_close(negative[1].offset, 0.5);
        let many: Vec<(Option<f32>, Rgba8)> = (0..300)
            .map(|index| (Some(index as f32 / 300.0), red))
            .collect();
        assert_eq!(normalize_stops(many).len(), MAX_GRADIENT_STOPS);
    }

    #[test]
    fn computed_border_widths_zero_none_and_hidden_sides() {
        let (doc, node) = style_of("border-width: 5px; border-style: solid none hidden dashed");
        let widths = doc
            .with_computed_style(node, computed_border_widths)
            .expect("computed style");
        assert_close(widths.top, 5.0);
        assert_close(widths.right, 0.0);
        assert_close(widths.bottom, 0.0);
        assert_close(widths.left, 5.0);
    }

    #[test]
    fn clip_path_boxes_use_inset_rounded_radii() {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let padding_rect = PhysicalRect {
            x: 2.0,
            y: 2.0,
            width: 96.0,
            height: 96.0,
        };
        let content_rect = PhysicalRect {
            x: 5.0,
            y: 5.0,
            width: 90.0,
            height: 90.0,
        };
        let margin_rect = PhysicalRect {
            x: -2.0,
            y: -2.0,
            width: 104.0,
            height: 104.0,
        };
        let border = PhysicalEdges {
            top: 2.0,
            right: 2.0,
            bottom: 2.0,
            left: 2.0,
        };
        let padding = PhysicalEdges {
            top: 3.0,
            right: 3.0,
            bottom: 3.0,
            left: 3.0,
        };
        let cases = [
            ("border-box", rect, 20.0, 10.0),
            ("padding-box", padding_rect, 18.0, 8.0),
            ("content-box", content_rect, 15.0, 5.0),
        ];
        for (keyword, expected_rect, expected_rx, expected_ry) in cases {
            let (doc, node) = style_of(&format!(
                "clip-path: {keyword}; border-radius: 20px / 10px; \
                 border: 2px solid black; padding: 3px"
            ));
            let clip = doc
                .with_computed_style(node, |cv| {
                    let radii = border_radii(cv, rect);
                    extract_clip_path(
                        cv,
                        rect,
                        padding_rect,
                        content_rect,
                        margin_rect,
                        radii,
                        border,
                        padding,
                    )
                })
                .expect("computed style")
                .expect("clip path");
            match clip {
                ClipShape::RoundedRectElliptical { rect: got, radii } => {
                    assert_close(got.x, expected_rect.x);
                    assert_close(got.y, expected_rect.y);
                    assert_close(got.width, expected_rect.width);
                    assert_close(got.height, expected_rect.height);
                    assert_close(radii[0].rx, expected_rx);
                    assert_close(radii[0].ry, expected_ry);
                }
                other => panic!("expected rounded clip for {keyword}, got {other:?}"),
            }
        }
    }

    fn effect_spec_for(css: &str) -> EffectLayerSpec {
        let html = format!(
            "<!doctype html><html><head><style>#t{{{css}}}</style></head>\
             <body><div id='t'></div></body></html>"
        );
        effect_spec_in(&html)
    }

    fn effect_spec_in(html: &str) -> EffectLayerSpec {
        use wave_layout::geometry::PhysicalPoint;
        use wave_layout::LayoutEngine;
        use wave_text::TextContext;
        let mut doc = Document::from_html(html);
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut layout = LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let node = doc
            .query_selector(doc.root(), "#t")
            .expect("selector")
            .expect("node");
        let view = layout.view();
        let piece = view.first_piece(node).expect("fragment");
        let origin = PhysicalPoint { x: 0.0, y: 0.0 };
        doc.with_computed_style(node, |cv| {
            extract_effect_spec(cv, &doc, view, piece, origin)
        })
        .expect("computed style")
    }

    #[test]
    fn effect_spec_extracts_isolation() {
        assert!(effect_spec_for("isolation: isolate; width: 10px; height: 10px").isolation);
        assert!(!effect_spec_for("isolation: auto; width: 10px; height: 10px").isolation);
    }

    #[test]
    fn effect_spec_lowers_document_filter_references() {
        let spec = effect_spec_in(
            "<!doctype html><svg><filter id='blur'><feGaussianBlur stddeviation='3'/></filter>\
             <filter id='alpha'><feGaussianBlur in='SourceAlpha' stdDeviation='3'/></filter>\
             </svg><div id='t' style='filter: url(#blur) url(#alpha) url(#none) invert(1)'></div>",
        );
        assert_eq!(spec.filters.len(), 2, "{:?}", spec.filters);
        assert_eq!(spec.filters[0], FilterOp::GaussianBlur(3.0));
        assert!(matches!(spec.filters[1], FilterOp::ColorMatrix(_)));
    }

    #[test]
    fn effect_spec_lowers_svg_data_url_filter_references() {
        let spec = effect_spec_for(
            "filter: url(\"data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg'>\
             <filter id='b'><feGaussianBlur stdDeviation='4' /></filter></svg>#b\")",
        );
        assert_eq!(spec.filters, vec![FilterOp::GaussianBlur(4.0)]);
        let backdrop = effect_spec_for(
            "backdrop-filter: url(\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'%3E\
             %3Cfilter id='b'%3E%3CfeGaussianBlur stdDeviation='2'/%3E%3C/filter%3E%3C/svg%3E#b\")",
        );
        assert_eq!(backdrop.backdrop_filters, vec![FilterOp::GaussianBlur(2.0)]);
    }

    #[test]
    fn gradient_background_size_auto_uses_origin_rect_dimension() {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 80.0,
        };
        let layers = layers_for(
            "background-image: linear-gradient(red, blue); \
             background-size: 20px auto; background-repeat: no-repeat",
            rect,
        );
        let BackgroundLayer::LinearGradient {
            rect: layer_rect, ..
        } = &layers[0]
        else {
            panic!("expected linear gradient");
        };
        assert_close(layer_rect.width, 20.0);
        assert_close(layer_rect.height, 80.0);
        let layers = layers_for(
            "background-image: linear-gradient(red, blue); \
             background-size: auto 30px; background-repeat: no-repeat",
            rect,
        );
        let BackgroundLayer::LinearGradient {
            rect: layer_rect, ..
        } = &layers[0]
        else {
            panic!("expected linear gradient");
        };
        assert_close(layer_rect.width, 100.0);
        assert_close(layer_rect.height, 30.0);
    }

    #[test]
    fn fixed_attachment_layer_sizes_against_viewport() {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let viewport = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 300.0,
            height: 200.0,
        };
        let (doc, node) = style_of(
            "background-image: linear-gradient(red, blue), linear-gradient(blue, red); \
             background-attachment: fixed, scroll; background-repeat: no-repeat",
        );
        let layers = doc
            .with_computed_style(node, |cv| {
                let radii = border_radii(cv, rect);
                let border = computed_border_widths(cv);
                extract_background_layers_with_viewport(
                    cv,
                    Some(node),
                    rect,
                    rect,
                    rect,
                    radii,
                    border,
                    PhysicalEdges::default(),
                    None,
                    Some(viewport),
                )
            })
            .expect("computed style");
        assert_eq!(layers.len(), 2);
        let BackgroundLayer::LinearGradient {
            rect: scroll_rect, ..
        } = &layers[0]
        else {
            panic!("expected scroll linear gradient");
        };
        assert_close(scroll_rect.width, 100.0);
        assert_close(scroll_rect.height, 100.0);
        let BackgroundLayer::LinearGradient {
            rect: fixed_rect, ..
        } = &layers[1]
        else {
            panic!("expected fixed linear gradient");
        };
        assert_close(fixed_rect.width, 300.0);
        assert_close(fixed_rect.height, 200.0);
    }

    #[test]
    fn extract_box_shadows_carries_elliptical_radii_pairs() {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let (doc, node) = style_of("border-radius: 10px / 5px; box-shadow: 2px 3px 4px black");
        let shadows = doc
            .with_computed_style(node, |cv| {
                let radii = border_radii(cv, rect);
                extract_box_shadows(cv, rect, radii)
            })
            .expect("computed style");
        assert_eq!(shadows.len(), 1);
        assert_eq!(
            shadows[0].radii_xy,
            Some([10.0, 5.0, 10.0, 5.0, 10.0, 5.0, 10.0, 5.0])
        );
        assert!(shadows[0].radii.iter().all(|r| (*r - 10.0).abs() < 1e-3));
    }

    #[test]
    fn calc_background_size_clamped_to_zero_omits_layer() {
        struct SingleBgProvider(f32, f32);
        impl PaintResourceProvider for SingleBgProvider {
            fn background_image(&self, _node: NodeId, _url: &str) -> Option<(u64, f32, f32)> {
                Some((42, self.0, self.1))
            }
        }
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 50.0,
        };
        let (doc, node) = style_of(
            "background-image: url(a.png); background-repeat: no-repeat; \
             background-size: calc(50px + 50%) calc(10px - 50%)",
        );
        let provider = SingleBgProvider(32.0, 32.0);
        let layers = doc
            .with_computed_style(node, |cv| {
                extract_background_layers(
                    cv,
                    Some(node),
                    rect,
                    rect,
                    rect,
                    [CornerRadius::ZERO; 4],
                    PhysicalEdges::default(),
                    PhysicalEdges::default(),
                    Some(&provider),
                )
            })
            .expect("computed style");
        assert!(layers.is_empty(), "zero-height calc() omits background");
    }

    #[test]
    fn intrinsic_size_one_sided_and_cover_contain_match_css_backgrounds() {
        let area = [80.0, 100.0];
        let only_w = IntrinsicSize::from_provider(60.0, 0.0);
        assert_eq!(only_w.auto(area), [60.0, 100.0]);
        assert_eq!(only_w.cover_or_contain(area, false), [80.0, 100.0]);
        assert_eq!(only_w.cover_or_contain(area, true), [80.0, 100.0]);
        assert_close(only_w.explicit_auto_axis(50.0, false, area), 60.0);
        assert_close(only_w.explicit_auto_axis(50.0, true, area), 100.0);

        let only_h = IntrinsicSize::from_provider(0.0, 60.0);
        assert_eq!(only_h.auto(area), [80.0, 60.0]);
        assert_eq!(only_h.cover_or_contain(area, false), [80.0, 100.0]);
        assert_eq!(only_h.cover_or_contain(area, true), [80.0, 100.0]);
        assert_close(only_h.explicit_auto_axis(50.0, true, area), 60.0);
        assert_close(only_h.explicit_auto_axis(50.0, false, area), 80.0);

        let ratio = IntrinsicSize::from_provider(-(4.0 / 6.0), 0.0);
        let contain = ratio.cover_or_contain(area, false);
        assert_close(contain[0], 200.0 / 3.0);
        assert_close(contain[1], 100.0);
        let cover = ratio.cover_or_contain(area, true);
        assert_close(cover[0], 80.0);
        assert_close(cover[1], 120.0);
    }

    #[test]
    fn caret_color_and_form_metrics_extract_computed_values() {
        let (doc, node) =
            style_of("color: transparent; caret-color: rgb(255, 0, 0); font: 16px/24px monospace");
        let (caret, metrics) = doc
            .with_computed_style(node, |cv| (caret_color(cv), form_control_metrics(cv)))
            .expect("computed style");
        assert_eq!(caret, Rgba8::new(255, 0, 0, 255));
        assert_close(metrics.0, 16.0);
        assert_close(metrics.1, 24.0);
    }

    #[test]
    fn effect_and_shadow_lists_cap_at_default_max_layers() {
        let cap = crate::DEFAULT_MAX_LAYERS as usize;
        let filter_css = format!("filter: {};", vec!["blur(1px)"; cap + 32].join(" "));
        let (doc, node) = style_of(&filter_css);
        let filters = doc
            .with_computed_style(node, |cv| extract_filters(cv, &doc))
            .expect("computed style");
        assert_eq!(filters.len(), cap);

        let box_css = format!("box-shadow: {};", vec!["0 0 red"; cap + 32].join(", "));
        let (doc, node) = style_of(&box_css);
        let shadows = doc
            .with_computed_style(node, |cv| {
                extract_box_shadows(cv, PhysicalRect::default(), [CornerRadius::ZERO; 4])
            })
            .expect("computed style");
        assert_eq!(shadows.len(), cap);

        let text_css = format!("text-shadow: {};", vec!["0 0 red"; cap + 32].join(", "));
        let (doc, node) = style_of(&text_css);
        let text = doc
            .with_computed_style(node, |cv| extract_text_shadows(cv))
            .expect("computed style");
        assert_eq!(text.len(), cap);

        let mask_css = format!(
            "mask-image: {};",
            vec!["linear-gradient(red, blue)"; cap + 32].join(", ")
        );
        let (doc, node) = style_of(&mask_css);
        let mask = doc
            .with_computed_style(node, |cv| {
                crate::effects_replaced::extract_mask_spec(
                    cv,
                    None,
                    PhysicalRect::default(),
                    PhysicalRect::default(),
                    PhysicalRect::default(),
                    [CornerRadius::ZERO; 4],
                    PhysicalEdges::default(),
                    PhysicalEdges::default(),
                    None,
                )
            })
            .expect("computed style");
        assert_eq!(mask.expect("mask").layers.len(), cap);
    }

    #[test]
    fn background_image_layers_cap_at_default_max_layers() {
        let cap = crate::DEFAULT_MAX_LAYERS as usize;
        let gradients: Vec<String> = (0..cap + 32)
            .map(|index| format!("linear-gradient({index}deg, red, blue)"))
            .collect();
        let css = format!("background-image: {};", gradients.join(", "));
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let layers = layers_for(&css, rect);
        assert_eq!(layers.len(), cap);
        let BackgroundLayer::LinearGradient { angle_deg, .. } = &layers[cap - 1] else {
            panic!("expected linear gradient");
        };
        assert_close(*angle_deg, 0.0);
        let BackgroundLayer::LinearGradient { angle_deg, .. } = &layers[0] else {
            panic!("expected linear gradient");
        };
        assert_close(*angle_deg, (cap - 1) as f32);
    }

    #[test]
    fn normalize_evenodd_reuses_a_repeated_shape() {
        let polygon = || {
            let mut path = BezPath::new();
            path.move_to(Point::new(0.0, 0.0));
            path.line_to(Point::new(40.0, 0.0));
            path.line_to(Point::new(40.0, 40.0));
            path.line_to(Point::new(0.0, 40.0));
            path.close_path();
            path.move_to(Point::new(10.0, 10.0));
            path.line_to(Point::new(10.0, 20.0));
            path.line_to(Point::new(20.0, 20.0));
            path.line_to(Point::new(20.0, 10.0));
            path.close_path();
            path
        };
        let mut first = polygon();
        normalize_evenodd(&mut first);
        let mut second = polygon();
        normalize_evenodd(&mut second);
        assert_eq!(first, second);
        let mut third = polygon();
        third.move_to(Point::new(50.0, 50.0));
        third.line_to(Point::new(60.0, 50.0));
        third.line_to(Point::new(50.0, 60.0));
        third.close_path();
        normalize_evenodd(&mut third);
        assert_ne!(first, third, "a different shape must not hit the cache");
    }

    #[test]
    fn normalize_evenodd_caps_flattened_points() {
        let mut simple = BezPath::new();
        simple.move_to(Point::new(0.0, 0.0));
        simple.line_to(Point::new(10.0, 0.0));
        simple.line_to(Point::new(0.0, 10.0));
        simple.close_path();
        assert!(normalize_evenodd(&mut simple));
        assert!(simple.elements().len() >= 4);
        assert_eq!(simple.elements().last(), Some(&PathEl::ClosePath));

        let mut large = BezPath::new();
        large.move_to(Point::new(0.0, 0.0));
        for index in 1..=MAX_CLIP_PATH_POINTS + 512 {
            let x = (index % 97) as f64;
            let y = (index % 53) as f64;
            large.line_to(Point::new(x, y));
        }
        large.close_path();
        assert!(!normalize_evenodd(&mut large));

        let mut far = BezPath::new();
        far.move_to(Point::new(0.0, 0.0));
        far.curve_to(
            Point::new(1e30, 1e30),
            Point::new(1e30, 0.0),
            Point::new(0.0, 0.0),
        );
        far.close_path();
        assert!(!normalize_evenodd(&mut far));
    }

    #[test]
    fn degenerate_basic_shapes_clip_to_an_empty_rect() {
        let rect = PhysicalRect {
            x: 1.0,
            y: 2.0,
            width: 100.0,
            height: 100.0,
        };
        for css in [
            "circle(0px)",
            "ellipse(0px 10px)",
            "polygon(0 0, 10px 10px)",
        ] {
            let (doc, node) = style_of(&format!("clip-path: {css}"));
            let clip = doc
                .with_computed_style(node, |cv| {
                    let radii = border_radii(cv, rect);
                    let border = computed_border_widths(cv);
                    let padding = PhysicalEdges::default();
                    extract_clip_path(cv, rect, rect, rect, rect, radii, border, padding)
                })
                .expect("computed style")
                .expect("clip path");
            match clip {
                ClipShape::Rect(got) => {
                    assert_eq!(got.width, 0.0, "{css}");
                    assert_eq!(got.height, 0.0, "{css}");
                    assert_eq!((got.x, got.y), (rect.x, rect.y), "{css}");
                }
                other => panic!("expected empty rect clip for {css}, got {other:?}"),
            }
        }
        let (doc, node) = style_of("clip-path: none");
        let clip = doc.with_computed_style(node, |cv| {
            let radii = border_radii(cv, rect);
            let border = computed_border_widths(cv);
            let padding = PhysicalEdges::default();
            extract_clip_path(cv, rect, rect, rect, rect, radii, border, padding)
        });
        assert!(clip.expect("computed style").is_none());
    }
}
