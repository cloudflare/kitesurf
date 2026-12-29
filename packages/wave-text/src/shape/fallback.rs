//! Fallback metrics and glyphs for text that no font covers.

use icu_properties::props::{
    DefaultIgnorableCodePoint, EastAsianWidth, ExtendedPictographic, GeneralCategory,
};
use icu_properties::{CodePointMapData, CodePointSetData};
use unicode_segmentation::UnicodeSegmentation;

use super::run::{ShapeRunParams, ShapedBuffer, ShapedGlyph, is_spacing_skippable, is_word_space};
use super::{
    FALLBACK_ADVANCE_RATIO, FALLBACK_HALF_RATIO, FALLBACK_WIDE_RATIO, emoji_presentation_for_text,
};

pub(super) fn measure_fallback_advance(
    params: &ShapeRunParams<'_>,
    trim_local_offset: usize,
) -> (f32, f32) {
    let mut total = 0.0;
    let mut trailing = 0.0;
    for unit in fallback_chars(params.text) {
        let advance = unit.ratio * params.font_size_px + fallback_spacing(params, &unit);
        total += advance;
        if unit.offset >= trim_local_offset {
            trailing += advance;
        }
    }
    (total, trailing)
}

/// Letter and word spacing one fallback unit draws; measuring and shaping share it.
fn fallback_spacing(params: &ShapeRunParams<'_>, unit: &FallbackChar) -> f32 {
    if params.letter_spacing == 0.0 && params.word_spacing == 0.0 {
        return 0.0;
    }
    let starts_grapheme = params.letter_spacing == 0.0 || unit.starts_grapheme;
    if !starts_grapheme || is_spacing_skippable(unit.ch) {
        return 0.0;
    }
    let word = if is_word_space(Some(unit.ch)) {
        params.word_spacing
    } else {
        0.0
    };
    params.letter_spacing + word
}

/// One character of text that no font covers, with its advance in em.
/// Measuring and shaping both read these, so a line is as wide as its words were measured.
struct FallbackChar {
    offset: usize,
    ch: char,
    ratio: f32,
    starts_grapheme: bool,
}

fn fallback_chars(text: &str) -> impl Iterator<Item = FallbackChar> + '_ {
    let ascii = text.is_ascii();
    text.grapheme_indices(true)
        .flat_map(move |(start, grapheme)| {
            let is_one_glyph = !ascii && is_one_wide_glyph(grapheme);
            grapheme.char_indices().map(move |(local, ch)| {
                let ratio = if ascii {
                    FALLBACK_ADVANCE_RATIO
                } else if is_one_glyph && local == 0 {
                    FALLBACK_WIDE_RATIO
                } else if is_one_glyph {
                    0.0
                } else {
                    fallback_ratio(ch)
                };
                FallbackChar {
                    offset: start + local,
                    ch,
                    ratio,
                    starts_grapheme: local == 0,
                }
            })
        })
}

/// Whether a grapheme of several characters draws as a single full-width glyph: an emoji
/// sequence, a flag, or a wide letter with its marks or conjoining vowels.
fn is_one_wide_glyph(grapheme: &str) -> bool {
    let mut chars = grapheme.chars();
    let (Some(base), Some(_)) = (chars.next(), chars.next()) else {
        return false;
    };
    let is_joined_emoji = grapheme.contains('\u{200D}')
        && CodePointSetData::new::<ExtendedPictographic>().contains(base);
    is_joined_emoji
        || emoji_presentation_for_text(grapheme)
        || fallback_ratio(base) == FALLBACK_WIDE_RATIO
}

/// Advance in em of a character that no font covers, from its Unicode properties.
/// Letters of other scripts vary too much between fonts, so they share a middle value.
fn fallback_ratio(ch: char) -> f32 {
    let is_mark = matches!(
        CodePointMapData::<GeneralCategory>::new().get(ch),
        GeneralCategory::NonspacingMark | GeneralCategory::EnclosingMark
    );
    if is_mark || CodePointSetData::new::<DefaultIgnorableCodePoint>().contains(ch) {
        return 0.0;
    }
    match CodePointMapData::<EastAsianWidth>::new().get(ch) {
        EastAsianWidth::Wide | EastAsianWidth::Fullwidth => FALLBACK_WIDE_RATIO,
        EastAsianWidth::Halfwidth => FALLBACK_HALF_RATIO,
        _ => FALLBACK_ADVANCE_RATIO,
    }
}

pub(super) fn shape_fallback_units(params: &ShapeRunParams<'_>, out: &mut ShapedBuffer) -> f32 {
    let mark = out.glyphs.len();
    let mut advance = 0.0;
    for unit in fallback_chars(params.text) {
        advance += push_fallback_unit_glyph(out, params, unit.offset, unit.ch, unit.ratio);
    }
    if params.is_rtl {
        out.glyphs[mark..].reverse();
    }
    advance
}
fn push_fallback_unit_glyph(
    out: &mut ShapedBuffer,
    params: &ShapeRunParams<'_>,
    offset: usize,
    ch: char,
    ratio: f32,
) -> f32 {
    let (x_advance, y_advance) = if params.is_vertical {
        (0.0, ratio)
    } else {
        (ratio, 0.0)
    };
    let cluster = params
        .source_offset
        .saturating_add(u32::try_from(offset).unwrap_or(u32::MAX));
    out.glyphs.push(ShapedGlyph {
        glyph_id: u32::from(ch),
        cluster,
        x_advance,
        y_advance,
        x_offset: 0.0,
        y_offset: 0.0,
        flags: 0,
    });
    ratio
}
