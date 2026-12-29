// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Filter, decoration, shadow and misc paint reads from a Sand computed style.

use sand::computed::bg_filters::FilterOp as SandFilterOp;
use sand::computed::{FontStyle as SandFontStyle, LineHeightValue, OverflowMode, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_dom::Document;
use wave_text::fonts::FontStyle;

use super::{current_color, resolve_color, resolve_length};
use crate::backgrounds_text::{TextDecorationSpec, TextShadowSpec};
use crate::{BlendModeKind, FilterOp, Rgba8};

/// Sand blend modes in declaration order; plus-lighter paints as normal.
const BLEND_MODES: [BlendModeKind; 17] = [
    BlendModeKind::Normal,
    BlendModeKind::Multiply,
    BlendModeKind::Screen,
    BlendModeKind::Overlay,
    BlendModeKind::Darken,
    BlendModeKind::Lighten,
    BlendModeKind::Difference,
    BlendModeKind::Exclusion,
    BlendModeKind::ColorDodge,
    BlendModeKind::ColorBurn,
    BlendModeKind::HardLight,
    BlendModeKind::SoftLight,
    BlendModeKind::Hue,
    BlendModeKind::Saturation,
    BlendModeKind::Color,
    BlendModeKind::Luminosity,
    BlendModeKind::Normal,
];

/// Resolve `(weight, style, stretch)` for text painted with `style`.
pub fn text_run_font(pool: &StylePool, style: StyleId) -> (f32, FontStyle, f32) {
    let box_ = pool.get(style);
    let width = match pool.ext_value(box_.ext, PropertyId::FontWidth) {
        Some(ExtValue::Percent(pct)) => *pct,
        _ => 100.0,
    };
    (box_.font_weight, sand_font_style(box_.font_style), width)
}

fn sand_font_style(value: SandFontStyle) -> FontStyle {
    match value.as_str() {
        "normal" => FontStyle::Normal,
        "italic" => FontStyle::Italic,
        _ => FontStyle::Oblique(value.degrees()),
    }
}

/// Map a Sand blend mode to the paint blend mode kind.
pub fn blend_mode(pool: &StylePool, style: StyleId) -> BlendModeKind {
    let mode = pool.paint(pool.get(style).paint).mix_blend_mode;
    BLEND_MODES[mode as usize]
}

/// Extract the `filter` list of `style`, lowering `url()` references.
pub fn extract_filters(pool: &StylePool, style: StyleId, doc: &Document) -> Vec<FilterOp> {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    let mut ops = Vec::with_capacity(effects.filters.len());
    for op in &effects.filters {
        push_filter(pool, style, doc, op, &mut ops);
    }
    ops
}

fn push_filter(
    pool: &StylePool,
    style: StyleId,
    doc: &Document,
    op: &SandFilterOp,
    ops: &mut Vec<FilterOp>,
) {
    use crate::style_extract as se;
    match op {
        SandFilterOp::Blur(v) => ops.push(FilterOp::GaussianBlur(*v)),
        SandFilterOp::Brightness(v) => ops.push(FilterOp::ColorMatrix(se::brightness_matrix(*v))),
        SandFilterOp::Contrast(v) => ops.push(FilterOp::ColorMatrix(se::contrast_matrix(*v))),
        SandFilterOp::Grayscale(v) => ops.push(FilterOp::ColorMatrix(se::grayscale_matrix(*v))),
        SandFilterOp::HueRotate(v) => {
            ops.push(FilterOp::ColorMatrix(se::hue_rotate_matrix(v.to_radians())));
        }
        SandFilterOp::Invert(v) => ops.push(FilterOp::ColorMatrix(se::invert_matrix(*v))),
        SandFilterOp::Opacity(v) => ops.push(FilterOp::ColorMatrix(se::alpha_matrix(*v))),
        SandFilterOp::Saturate(v) => ops.push(FilterOp::ColorMatrix(se::saturate_matrix(*v))),
        SandFilterOp::Sepia(v) => ops.push(FilterOp::ColorMatrix(se::sepia_matrix(*v))),
        SandFilterOp::DropShadow {
            offset_x: dx,
            offset_y: dy,
            blur,
            color,
        } => ops.push(FilterOp::DropShadow {
            dx: *dx,
            dy: *dy,
            blur: *blur,
            color: resolve_color(pool, style, *color),
        }),
        SandFilterOp::Url(url) => push_url_filter(doc, url, ops),
    }
}

/// Extract the `backdrop-filter` list of `style`, lowering `url()` references.
pub fn extract_backdrop_filters(pool: &StylePool, style: StyleId, doc: &Document) -> Vec<FilterOp> {
    let ext = pool.get(style).ext;
    let Some(ExtValue::List { items, .. }) = pool.ext_value(ext, PropertyId::BackdropFilter) else {
        return Vec::new();
    };
    let mut ops = Vec::with_capacity(items.len());
    for item in items.iter() {
        if let ExtValue::Url(url) = item {
            push_url_filter(doc, url, &mut ops);
        } else if let Some(op) = ext_filter_op(item) {
            push_filter(pool, style, doc, &op, &mut ops);
        }
    }
    ops
}

fn ext_filter_op(item: &ExtValue) -> Option<SandFilterOp> {
    let ExtValue::Func { name, args } = item else {
        return None;
    };
    match (*name, args.as_ref()) {
        ("blur", ExtValue::Px(px)) => Some(SandFilterOp::Blur(*px)),
        ("brightness", ExtValue::Number(f)) => Some(SandFilterOp::Brightness(*f)),
        ("contrast", ExtValue::Number(f)) => Some(SandFilterOp::Contrast(*f)),
        ("grayscale", ExtValue::Number(f)) => Some(SandFilterOp::Grayscale(*f)),
        ("hue-rotate", ExtValue::Angle(deg)) => Some(SandFilterOp::HueRotate(*deg)),
        ("invert", ExtValue::Number(f)) => Some(SandFilterOp::Invert(*f)),
        ("opacity", ExtValue::Number(f)) => Some(SandFilterOp::Opacity(*f)),
        ("saturate", ExtValue::Number(f)) => Some(SandFilterOp::Saturate(*f)),
        ("sepia", ExtValue::Number(f)) => Some(SandFilterOp::Sepia(*f)),
        ("drop-shadow", ExtValue::List { items, .. }) => {
            let [ExtValue::Color(color), ExtValue::Px(dx), ExtValue::Px(dy), ExtValue::Px(blur)] =
                items.as_ref()
            else {
                return None;
            };
            Some(SandFilterOp::DropShadow {
                offset_x: *dx,
                offset_y: *dy,
                blur: *blur,
                color: *color,
            })
        }
        _ => None,
    }
}

fn push_url_filter(doc: &Document, url: &str, ops: &mut Vec<FilterOp>) {
    crate::reference_filter::push_url_reference_filter(url, doc, ops);
}

/// Extract a text-decoration spec for one element, if it declares decoration lines.
pub fn extract_text_decoration(
    pool: &StylePool,
    style: StyleId,
    font_size: f32,
) -> Option<TextDecorationSpec> {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    // Sand's underline, overline and line-through bits equal the wave flags.
    let flags = paint.text_decoration_line & 0x07;
    if flags == 0 {
        return None;
    }
    let color = resolve_color(pool, style, paint.text_decoration_color);
    let thickness = match pool.ext_value(box_.ext, PropertyId::TextDecorationThickness) {
        Some(ExtValue::LengthPct(lp)) => resolve_length(pool, *lp, font_size.max(0.0)).max(1.0),
        _ => (font_size * 0.1).max(1.0),
    };
    Some(TextDecorationSpec {
        flags,
        color,
        thickness,
    })
}

/// Extract the computed text-shadow list for one element.
pub fn extract_text_shadows(pool: &StylePool, style: StyleId) -> Vec<TextShadowSpec> {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    effects
        .text_shadows
        .iter()
        .map(|s| TextShadowSpec {
            dx: s.offset_x,
            dy: s.offset_y,
            blur: s.blur,
            color: resolve_color(pool, style, s.color),
        })
        .collect()
}

/// Extract `object-fit` from computed style.
pub fn object_fit(pool: &StylePool, style: StyleId) -> crate::effects_replaced::ObjectFit {
    use crate::effects_replaced::ObjectFit as Fit;
    match pool.ext_value(pool.get(style).ext, PropertyId::ObjectFit) {
        Some(ExtValue::Keyword("none")) => Fit::None,
        Some(ExtValue::Keyword("contain")) => Fit::Contain,
        Some(ExtValue::Keyword("cover")) => Fit::Cover,
        Some(ExtValue::Keyword("scale-down")) => Fit::ScaleDown,
        // "cover scale-down" computes to cover.
        Some(ExtValue::List { .. }) => Fit::Cover,
        _ => Fit::Fill,
    }
}

/// Extract the computed `accent-color` or fall back to a visible accent.
pub fn accent_color(pool: &StylePool, style: StyleId) -> Rgba8 {
    match pool.ext_value(pool.get(style).ext, PropertyId::AccentColor) {
        Some(ExtValue::Color(color)) => resolve_color(pool, style, *color),
        _ => Rgba8::new(0, 95, 204, 255),
    }
}

/// Extract the computed `caret-color`, falling back to `currentColor` for `auto`.
pub fn caret_color(pool: &StylePool, style: StyleId) -> Rgba8 {
    match pool.ext_value(pool.get(style).ext, PropertyId::CaretColor) {
        Some(ExtValue::Color(color)) => resolve_color(pool, style, *color),
        _ => resolve_color(pool, style, current_color(pool, style)),
    }
}

/// Extract computed `(font_size, line_height)` in CSS pixels for form controls.
pub fn form_control_metrics(pool: &StylePool, style: StyleId) -> (f32, f32) {
    let box_ = pool.get(style);
    let raw = box_.used_font_size(pool.effective_zoom(style));
    let font_size = (raw.is_finite() && raw > 0.0)
        .then_some(raw)
        .unwrap_or(16.0);
    let line_height = match box_.line_height {
        LineHeightValue::Normal => font_size * 1.2,
        LineHeightValue::Number(n) => (font_size * n).max(1.0),
        LineHeightValue::Px(px) => px.max(1.0),
    };
    let used = wave_layout::style_extract::used_font_size(font_size);
    (used, line_height)
}

/// Return `(clip_x, clip_y)` indicating whether CSS `overflow` clips each axis.
pub fn overflow_clips_axes(pool: &StylePool, style: StyleId) -> (bool, bool) {
    let box_ = pool.get(style);
    (
        box_.overflow_x != OverflowMode::Visible,
        box_.overflow_y != OverflowMode::Visible,
    )
}

#[cfg(test)]
mod tests;
