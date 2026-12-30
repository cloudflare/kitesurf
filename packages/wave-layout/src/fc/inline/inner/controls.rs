// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Form control text sizes, baselines and field boxes.

use crate::BoxId;
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, PhysicalSize};
use crate::style_extract::BoxStyle;
use super::fonts::{resolve_style_font, style_font_box, whole_metric};
use super::NodeId;
use super::shape::{part_metrics, shape_features_for, shape_options};
use wave_text::fonts::FontId;
use wave_text::shape::{ShapedBuffer, ShapeRunParams};

pub(crate) fn control_text_size(
    text: &mut wave_text::TextContext,
    style: &BoxStyle,
    value: &str,
) -> PhysicalSize {
    let fonts = &text.fonts;
    let resolved = resolve_style_font(fonts, style, value.chars().next());
    let font = resolved.map(|face| face.id);
    let blob = font.and_then(|id| fonts.font_blob(id));
    let params = ShapeRunParams {
        font_id: font.map_or(0, FontId::index),
        font_generation: fonts.generation(),
        font_bytes: blob.map_or(&[], |(b, _)| b.data()),
        font_blob: blob.map(|(b, _)| b),
        face_index: blob.map_or(0, |(_, index)| index),
        font_size_px: style.font_size,
        text: value,
        source_offset: 0,
        is_rtl: style.direction == Direction::Rtl,
        is_vertical: false,
        letter_spacing: style.letter_spacing(),
        word_spacing: style.word_spacing(),
        options: shape_options(
            style,
            resolved.map_or(style.font_weight, |face| face.weight),
        ),
    };
    let height = part_metrics(fonts, font, style).2;
    let features = shape_features_for(style);
    let width = if value.is_empty() {
        0.0
    } else {
        text.shaper
            .measure_run_advance_with_features(
                params,
                &features,
                value.len(),
                &mut ShapedBuffer::default(),
            )
            .0
    };
    PhysicalSize { width, height }
}

const COLOR_SWATCH_INSET: f32 = 4.0;

fn is_button_input(doc: &wave_dom::Document, node_id: NodeId) -> bool {
    let Some(el) = doc.element(node_id) else {
        return false;
    };
    if !el.ns().is_html() || &**doc.tag_name(el) != "input" {
        return false;
    }
    let kind = doc
        .attr(node_id, &markup5ever::LocalName::from("type"))
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(kind.as_str(), "button" | "submit" | "reset")
}

pub(super) fn is_image_button(ctx: &LayoutCtx<'_>, id: BoxId) -> bool {
    let Some(doc) = ctx.doc else { return false };
    let node = ctx.boxes.get(id).and_then(|node| node.node_id);
    node.and_then(|node| doc.element(node))
        .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "input")
}

/// A checkbox, radio button or range input sits on its border box. Without its native look it sits
/// on its margin box, like any empty inline-block. A button input keeps its native look, which
/// ignores the line height, until the page gives it a border or a background of its own.
pub(crate) fn has_native_look(doc: &wave_dom::Document, node_id: NodeId) -> bool {
    let appearance = doc.with_computed_style(node_id, |cv| cv.get_box().appearance);
    let is_native = appearance.map(|kind| {
        let native = kind != style::values::computed::Appearance::None;
        if native && is_button_input(doc, node_id) {
            !doc.has_page_look(node_id)
        } else {
            native
        }
    });
    is_native.unwrap_or(true)
}

/// First baseline of a form control as a block, measured from its border box top.
pub(crate) fn control_baseline(
    ctx: &LayoutCtx<'_>,
    id: BoxId,
    content_top: f32,
    content_height: f32,
    style: &BoxStyle,
) -> Option<f32> {
    let doc = ctx.doc?;
    let el = doc.element(ctx.boxes.get(id)?.node_id?)?;
    if el.ns().is_html() && &**doc.tag_name(el) == "textarea" && !style.writing_mode.is_vertical() {
        if style.hides_baselines() {
            return None;
        }
        let (_, ascent, normal) = text_field_metrics(Some(&ctx.text.fonts), style);
        let lead = (style.line_height.unwrap_or(normal) - normal) * 0.5;
        return Some(content_top + lead + ascent);
    }
    text_input_baseline(ctx, id, content_top, content_height, style)
}

/// Baseline of a control whose content is one line, measured from its border box top.
pub(super) fn text_input_baseline(
    ctx: &LayoutCtx<'_>,
    id: BoxId,
    content_top: f32,
    content_height: f32,
    style: &BoxStyle,
) -> Option<f32> {
    let node_id = ctx.boxes.get(id)?.node_id?;
    let doc = ctx.doc?;
    let el = doc.element(node_id)?;
    if !el.ns().is_html() || style.writing_mode.is_vertical() {
        return None;
    }
    let native = has_native_look(doc, node_id);
    if &**doc.tag_name(el) == "select" {
        let is_list = crate::box_builder::listbox_rows(doc, node_id, el).is_some();
        if is_list || style.hides_baselines() {
            return None;
        }
        // The native look ignores the line height and leaves one pixel over and under the line.
        let (ascent, descent) = style_font_box(&ctx.text.fonts, style);
        let line = if native {
            ascent + descent + 2.0
        } else {
            style.line_height.unwrap_or(ascent + descent)
        };
        let lead = ((content_height - line) * 0.5).max(0.0);
        return Some(content_top + lead + ((line + ascent - descent) * 0.5).floor());
    }
    if &**doc.tag_name(el) != "input" {
        return None;
    }
    let kind = doc
        .attr(node_id, &markup5ever::LocalName::from("type"))
        .unwrap_or("")
        .to_ascii_lowercase();
    if kind == "hidden" {
        return None;
    }
    if matches!(kind.as_str(), "checkbox" | "radio" | "range") {
        return native.then_some(content_top + content_height);
    }
    // An image button that shows text is no replaced box. Others sit on their margin box.
    if kind == "image" {
        return None;
    }
    if style.hides_baselines() {
        return is_button_input(doc, node_id).then_some(content_top + content_height);
    }
    if kind == "color" {
        // The baseline is the bottom of the swatch, or its middle when it is small.
        let bottom = content_height - COLOR_SWATCH_INSET;
        return Some(content_top + bottom.max(content_height * 0.5 + 2.0));
    }
    if kind == "file" {
        let line = crate::fc::file_input::file_line(doc, node_id, Some(&ctx.text.fonts), style);
        return Some(content_top + line.above);
    }
    if native && is_button_input(doc, node_id) {
        return Some(control_line_baseline(
            Some(&ctx.text.fonts),
            style,
            content_top,
            content_height,
        ));
    }
    let (_, ascent, descent, _) = text_field_box(Some(&ctx.text.fonts), style);
    Some(content_top + (content_height + ascent - descent) * 0.5)
}

/// Baseline of a control's one line of text, from its border box top. The line has its font's line
/// height, and starts at the top when it is taller than the box.
fn control_line_baseline(
    fonts: Option<&wave_text::fonts::FontRegistry>,
    style: &BoxStyle,
    content_top: f32,
    content_height: f32,
) -> f32 {
    let (_, ascent, descent, line) = text_field_box(fonts, style);
    let lead = ((content_height - line) * 0.5).max(0.0);
    content_top + lead + (line + ascent - descent) * 0.5
}

pub(crate) fn text_field_metrics(
    fonts: Option<&wave_text::fonts::FontRegistry>,
    style: &BoxStyle,
) -> (f32, f32, f32) {
    let (average, ascent, _descent, height) = text_field_box(fonts, style);
    (average, ascent, height)
}

/// Average advance, ascent, descent and normal line height of the font of a control.
pub(crate) fn text_field_box(
    fonts: Option<&wave_text::fonts::FontRegistry>,
    style: &BoxStyle,
) -> (f32, f32, f32, f32) {
    let font_size = style.font_size.max(0.0);
    let id = fonts.and_then(|fonts| resolve_style_font(fonts, style, Some('x')).map(|r| r.id));
    let metrics = fonts
        .zip(id)
        .and_then(|(fonts, id)| fonts.metrics(id, font_size))
        .unwrap_or_else(|| wave_text::fonts::FontRegistry::fallback_metrics(font_size));
    let ascent = whole_metric(metrics.ascent);
    let descent = whole_metric(metrics.descent);
    let height = ascent + descent + metrics.line_gap.round();
    let raw = fonts
        .zip(id)
        .and_then(|(fonts, id)| fonts.char_advance_per_em(id, 'x'))
        .unwrap_or(0.6)
        * font_size;
    let average = if raw.fract() >= 0.5 { raw.ceil() } else { raw };
    (average, ascent, descent, height)
}
