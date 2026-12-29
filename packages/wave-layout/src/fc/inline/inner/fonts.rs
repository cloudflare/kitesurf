// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style font resolution and metrics.

use crate::style_extract::{BoxStyle, FontFamilyEntry};
use smallvec::SmallVec;
use super::geometry::{block_baseline, central_split};
use super::shape::part_metrics;
use super::super::baseline::ParentMetrics;
use wave_text::font_choice::FontChoices;
use wave_text::fonts::{FontFamilyRef, FontId, FontResolveOptions, ResolvedFont};

/// `resolve_style_font_text` through the choices kept in the text context. `font_key` is the
/// style's `font_choice_key`, which the caller computes once for many pieces of text.
#[inline]
pub(super) fn choose_font(
    choices: &mut FontChoices,
    fonts: &wave_text::fonts::FontRegistry,
    font_key: u64,
    style: &BoxStyle,
    text: &str,
    language: Option<&str>,
) -> Option<(FontId, f32)> {
    if fonts.is_empty() {
        return None;
    }
    choices.get_or_resolve(font_key, text, language, || {
        resolve_style_font_text(fonts, style, text, language)
            .map(|resolved| (resolved.id, resolved.weight))
    })
}
pub(crate) fn resolve_style_font(
    fonts: &wave_text::fonts::FontRegistry,
    style: &BoxStyle,
    ch: Option<char>,
) -> Option<ResolvedFont> {
    let Some(ch) = ch else {
        let key = style.font_choice_key();
        return fonts.cached_style_font(key, || resolve_style_font_text(fonts, style, "", None));
    };
    let mut buf = [0u8; 4];
    let text: &str = &*ch.encode_utf8(&mut buf);
    resolve_style_font_text(fonts, style, text, None)
}
#[cfg(test)]
thread_local! { pub(super) static RESOLVE_CORE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
fn resolve_style_font_text(
    fonts: &wave_text::fonts::FontRegistry,
    style: &BoxStyle,
    text: &str,
    language: Option<&str>,
) -> Option<ResolvedFont> {
    if fonts.is_empty() {
        return None;
    }
    #[cfg(test)]
    RESOLVE_CORE_CALLS.with(|calls| calls.set(calls.get() + 1));
    let options = FontResolveOptions {
        language,
        emoji_presentation: None,
    };
    if fonts.len() == 1 {
        return fonts.resolve_ordered_detailed_cluster(
            &[],
            style.font_weight,
            style.font_style,
            style.font_stretch(),
            text,
            options,
        );
    }
    if style.font_families.is_empty() {
        let generic = [FontFamilyRef::Generic(style.generic_family)];
        return fonts.resolve_ordered_detailed_cluster(
            &generic,
            style.font_weight,
            style.font_style,
            style.font_stretch(),
            text,
            options,
        );
    }
    let mut families: SmallVec<[FontFamilyRef<'_>; 4]> = SmallVec::new();
    let mut has_generic = false;
    for entry in style.font_families.iter() {
        match entry {
            FontFamilyEntry::Named(name) => families.push(FontFamilyRef::Named(name.as_ref())),
            FontFamilyEntry::Generic(generic) => {
                has_generic = true;
                families.push(FontFamilyRef::Generic(*generic));
            }
        }
    }
    if !has_generic {
        families.push(FontFamilyRef::Generic(style.generic_family));
    }
    fonts.resolve_ordered_detailed_cluster(
        &families,
        style.font_weight,
        style.font_style,
        style.font_stretch(),
        text,
        options,
    )
}
pub(crate) fn style_font_metrics(
    fonts: &wave_text::fonts::FontRegistry,
    style: &BoxStyle,
) -> wave_text::fonts::FontMetrics {
    let id = resolve_style_font(fonts, style, None).map(|resolved| resolved.id);
    rounded_metrics(fonts, id, style.font_size)
}
/// Font box of a style's font: rounded ascent and descent, with no leading.
pub(crate) fn style_font_box(
    fonts: &wave_text::fonts::FontRegistry,
    style: &BoxStyle,
) -> (f32, f32) {
    let metrics = style_font_metrics(fonts, style);
    (metrics.ascent, metrics.descent)
}
/// Where the font box of a run is across its line: how far from the block-start edge of the run,
/// which has the line's height, and how large. `font` drew the run, or `None` if nothing did.
pub(crate) fn run_font_box(
    fonts: &wave_text::fonts::FontRegistry,
    font: Option<u32>,
    style: &BoxStyle,
    central: bool,
) -> (f32, f32) {
    let (over, under, _) = match font {
        Some(font) => part_metrics(fonts, FontId::from_index(font), style),
        None => style_metrics(fonts, style),
    };
    let (ascent, descent) = style_font_box(fonts, style);
    let edge = |over: f32, under: f32| {
        let (over, under) = if central {
            central_split(over, under)
        } else {
            (over, under)
        };
        block_baseline(style.writing_mode, over, under)
    };
    (edge(over, under) - edge(ascent, descent), ascent + descent)
}
/// Round an ascent or descent to whole pixels. Exactly half a pixel is dropped.
pub(super) fn whole_metric(value: f32) -> f32 {
    (value - 0.5 - 1e-4).ceil()
}
/// Font metrics with a whole-pixel ascent and descent, for all line layout.
#[inline]
pub(crate) fn rounded_metrics(
    fonts: &wave_text::fonts::FontRegistry,
    font: Option<FontId>,
    font_size: f32,
) -> wave_text::fonts::FontMetrics {
    let mut metrics = font
        .and_then(|id| fonts.metrics(id, font_size))
        .unwrap_or_else(|| wave_text::fonts::FontRegistry::fallback_metrics(font_size));
    metrics.ascent = whole_metric(metrics.ascent);
    metrics.descent = whole_metric(metrics.descent);
    metrics
}
#[inline]
pub(crate) fn style_metrics(
    fonts: &wave_text::fonts::FontRegistry,
    style: &BoxStyle,
) -> (f32, f32, f32) {
    let id = resolve_style_font(fonts, style, None).map(|resolved| resolved.id);
    part_metrics(fonts, id, style)
}
pub(super) fn parent_metrics(
    fonts: &wave_text::fonts::FontRegistry,
    style: &BoxStyle,
) -> ParentMetrics {
    let m = style_font_metrics(fonts, style);
    let (ascent, descent) = if style.uses_central_baseline() {
        central_split(m.ascent, m.descent)
    } else {
        (m.ascent, m.descent)
    };
    ParentMetrics {
        ascent,
        descent,
        x_height: m.x_height,
        font_size: style.font_size,
    }
}
