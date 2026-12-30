//! Shaped glyph types and the run shaping entry points.

use crate::bidi_segment::grapheme_boundaries;
use harfrust::{Buffer, GlyphInfo, GlyphPosition};
use icu_properties::props::{DefaultIgnorableCodePoint, GeneralCategory};
use icu_properties::{CodePointMapData, CodePointSetData};
use linebender_resource_handle::Blob;

use super::cache::FontKey;
use super::fallback::shape_fallback_units;
use super::shape_with_cached_plan;
use super::{
    DEFAULT_WEIGHT, FLAG_UNSAFE_TO_BREAK, GLYPH_INFLATION_FACTOR, GLYPH_INFLATION_SLACK, Shaper,
};

/// One positioned glyph in a shaped run.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShapedGlyph {
    pub glyph_id: u32,
    /// Source UTF-8 byte offset of the cluster this glyph belongs to.
    pub cluster: u32,
    pub x_advance: f32,
    pub y_advance: f32,
    pub x_offset: f32,
    pub y_offset: f32,
    /// Bit 0 marks a glyph that is unsafe to break before.
    pub flags: u8,
}

/// A contiguous slice of glyphs shaped with one font and direction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedRun {
    pub font_id: u32,
    pub font_size_px: f32,
    pub glyph_start: u32,
    pub glyph_len: u32,
    pub source_start: u32,
    pub source_end: u32,
    pub advance: f32,
    pub is_rtl: bool,
    pub is_vertical: bool,
}

/// Flat glyph and run storage shared across a shaped text flow.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShapedBuffer {
    pub glyphs: Vec<ShapedGlyph>,
    pub runs: Vec<ShapedRun>,
}

impl ShapedBuffer {
    /// Drop all glyphs and runs while keeping their allocations.
    pub fn clear(&mut self) {
        self.glyphs.clear();
        self.runs.clear();
    }

    /// Return the glyph slice for `run`, or an empty slice if out of bounds.
    pub fn glyphs_for_run(&self, run: &ShapedRun) -> &[ShapedGlyph] {
        let start = run.glyph_start as usize;
        let Some(end) = start.checked_add(run.glyph_len as usize) else {
            return &[];
        };
        self.glyphs.get(start..end).unwrap_or(&[])
    }

    /// Sum the primary-axis advance of every run in the buffer.
    pub fn total_advance(&self) -> f32 {
        self.runs.iter().map(|run| run.advance).sum()
    }
}

/// OpenType and variation options for shaping one run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapeRunOptions {
    pub weight: f32,
    pub optical_size: bool,
    pub kerning: bool,
    pub ligatures: bool,
}

impl Default for ShapeRunOptions {
    fn default() -> Self {
        Self {
            weight: DEFAULT_WEIGHT,
            optical_size: true,
            kerning: true,
            ligatures: true,
        }
    }
}

/// Which capitals variant a run asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CapsMode {
    #[default]
    Normal,
    SmallCaps,
    AllSmallCaps,
    PetiteCaps,
    AllPetiteCaps,
    Unicase,
    TitlingCaps,
}

/// Extra OpenType features and language applied to one shaping call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShapeFeatures {
    pub small_caps: bool,
    pub caps: CapsMode,
    /// `unicase` with a small-caps fallback: lowercase uppercase letters and apply `smcp`.
    pub unicase_small_caps: bool,
    /// Set on the segments a missing caps feature synthesizes, to keep their cache apart.
    pub synthetic_caps: bool,
    pub extra_features: Box<[([u8; 4], u32)]>,
    pub language: Option<Box<str>>,
}

/// Text of neighbouring nodes a run is shaped between; the run owns none of its glyphs.
/// Lets kerning, ligature and joining decisions see across inline element boundaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShapeContext<'a> {
    pub before: &'a str,
    pub after: &'a str,
}

impl ShapeContext<'_> {
    pub(super) fn is_empty(&self) -> bool {
        self.before.is_empty() && self.after.is_empty()
    }
}

/// What one measurement asks of the shaper besides the run itself.
#[derive(Clone, Copy, Default)]
pub(super) struct MeasureOpts<'a> {
    pub(super) context: ShapeContext<'a>,
    pub(super) known_single_word: bool,
}

/// Parameters for shaping one run of text.
#[derive(Clone, Copy, Debug)]
pub struct ShapeRunParams<'a> {
    pub font_id: u32,
    pub font_generation: u32,
    pub font_bytes: &'a [u8],
    /// Shared font blob that avoids copying `font_bytes` per face.
    pub font_blob: Option<&'a Blob<u8>>,
    pub face_index: u32,
    pub font_size_px: f32,
    pub text: &'a str,
    pub source_offset: u32,
    pub is_rtl: bool,
    pub is_vertical: bool,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub options: ShapeRunOptions,
}

impl Shaper {
    /// Shape one run and append its glyphs and run record to `out`.
    pub fn shape_run(&mut self, params: ShapeRunParams<'_>, out: &mut ShapedBuffer) {
        self.shape_run_with_features(params, &ShapeFeatures::default(), out);
    }

    /// Shape one run with extra OpenType features and language.
    pub fn shape_run_with_features(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) {
        let resolved = self.resolve_caps_features(&params, features);
        let features = resolved.as_ref().unwrap_or(features);
        if features.caps != CapsMode::Normal && self.shape_synthetic_caps(params, features, out) {
            return;
        }
        self.shape_run_plain(params, features, out);
    }
    pub(super) fn shape_run_plain(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) {
        self.shape_run_plain_inner(params, features, out, true);
    }

    /// Shape one run without reading or writing the word-shape cache.
    fn shape_run_plain_uncached(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) {
        self.shape_run_plain_inner(params, features, out, false);
    }

    fn shape_run_plain_inner(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
        use_cache: bool,
    ) {
        let Ok(glyph_start) = u32::try_from(out.glyphs.len()) else {
            return;
        };
        if let Some(advance) = self.shape_ascii_run(params, features, out, false) {
            out.runs.push(build_run(params, glyph_start, advance, out));
            return;
        }
        let cache_entry = if use_cache {
            self.cache_entry_params(&params, features, false)
        } else {
            None
        };
        if let Some((key, variation)) = cache_entry {
            if let Some(entry) = self.cache.lookup(key, &params, variation) {
                let advance = self.cache.append_cached(entry, out, params);
                self.cache.hits = self.cache.hits.saturating_add(1);
                out.runs.push(build_run(params, glyph_start, advance, out));
                return;
            }
            self.cache.misses = self.cache.misses.saturating_add(1);
        }
        let unit_advance = self.shape_unit_glyphs(&params, features, out);
        if let Some((key, variation)) = cache_entry {
            let added = out.glyphs.get(glyph_start as usize..).unwrap_or(&[]);
            self.cache
                .insert(key, &params, added, unit_advance, variation);
        }
        let advance = scale_glyphs(&mut out.glyphs[glyph_start as usize..], params);
        out.runs.push(build_run(params, glyph_start, advance, out));
    }
    /// Shape a visible hyphen with extra shaping features and append it to `out`.
    pub fn shape_hyphen_with_features(
        &mut self,
        mut params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) -> ShapedRun {
        params.text = "-";
        let run_index = out.runs.len();
        self.shape_run_with_features(params, features, out);
        out.runs.get(run_index).copied().unwrap_or(ShapedRun {
            font_id: params.font_id,
            font_size_px: params.font_size_px,
            glyph_start: 0,
            glyph_len: 0,
            source_start: params.source_offset,
            source_end: params.source_offset.saturating_add(1),
            advance: 0.0,
            is_rtl: params.is_rtl,
            is_vertical: params.is_vertical,
        })
    }

    /// Measure total advance of one run with extra shaping features.
    #[inline]
    pub fn measure_run_advance_with_features(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim_local_offset: usize,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        self.measure(
            params,
            features,
            trim_local_offset,
            MeasureOpts::default(),
            scratch,
        )
    }

    pub(super) fn measure_uncached_advance(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim_local_offset: usize,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        let mark = scratch.glyphs.len();
        let run_mark = scratch.runs.len();
        self.shape_run_plain_uncached(params, features, scratch);
        let advance: f32 = scratch.runs[run_mark..].iter().map(|r| r.advance).sum();
        let trailing = if trim_local_offset >= params.text.len() {
            0.0
        } else {
            let trim_abs = params
                .source_offset
                .saturating_add(u32::try_from(trim_local_offset).unwrap_or(u32::MAX));
            scratch.glyphs[mark..]
                .iter()
                .filter(|g| g.cluster >= trim_abs)
                .map(|g| primary_advance(g, params.is_vertical))
                .sum()
        };
        scratch.glyphs.truncate(mark);
        scratch.runs.truncate(run_mark);
        (advance, trailing)
    }
    pub(super) fn shape_unit_glyphs(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) -> f32 {
        let Some((font_key, units_per_em)) = self.font_instance(params) else {
            return shape_fallback_units(params, out);
        };
        if units_per_em == 0 {
            return shape_fallback_units(params, out);
        }
        if let Some(advance) = self.shape_ascii_run(*params, features, out, true) {
            return advance;
        }
        self.shape_harfrust_units(params, features, font_key, units_per_em, out)
    }

    /// True when a run shaped to more glyphs than its input could plausibly produce.
    pub(super) fn glyph_count_exceeds_limit(input_len: usize, glyph_count: usize) -> bool {
        let limit = input_len
            .saturating_mul(GLYPH_INFLATION_FACTOR)
            .saturating_add(GLYPH_INFLATION_SLACK);
        glyph_count > limit
    }

    /// Shape with HarfRust when the ASCII table does not cover the run.
    #[inline(never)]
    fn shape_harfrust_units(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
        font_key: FontKey,
        units_per_em: u16,
        out: &mut ShapedBuffer,
    ) -> f32 {
        let variation = font_key.3;
        let Some(font) = self.font_cache.get(&font_key) else {
            return shape_fallback_units(params, out);
        };
        let shaped = shape_with_cached_plan(
            font,
            &mut self.buffer,
            &mut self.plan_cache,
            params,
            features,
            variation,
        );
        if !shaped {
            self.buffer.clear();
            return shape_fallback_units(params, out);
        }
        if Self::glyph_count_exceeds_limit(params.text.len(), self.buffer.glyph_infos().len()) {
            // Clearing keeps the capacity, which a hostile font can grow to hundreds of megabytes.
            self.buffer = Buffer::new();
            return shape_fallback_units(params, out);
        }
        let unit_scale = 1.0 / f32::from(units_per_em);
        let mut advance = 0.0;
        for (info, position) in self
            .buffer
            .glyph_infos()
            .iter()
            .zip(self.buffer.glyph_positions().iter())
        {
            let glyph = build_unit_glyph(info, position, unit_scale, params);
            advance += primary_advance(&glyph, params.is_vertical);
            out.glyphs.push(glyph);
        }
        advance
    }
}

pub(super) fn build_unit_glyph(
    info: &GlyphInfo,
    position: &GlyphPosition,
    unit_scale: f32,
    params: &ShapeRunParams<'_>,
) -> ShapedGlyph {
    let flags = if info.flags().is_unsafe_to_break() {
        FLAG_UNSAFE_TO_BREAK
    } else {
        0
    };
    let along = position.x_advance as f32 * unit_scale;
    let (x_advance, y_advance) = if params.is_vertical {
        (0.0, along)
    } else {
        (along, position.y_advance as f32 * unit_scale)
    };
    ShapedGlyph {
        glyph_id: info.glyph_id,
        cluster: params.source_offset.saturating_add(info.cluster),
        x_advance,
        y_advance,
        x_offset: position.x_offset as f32 * unit_scale,
        y_offset: -(position.y_offset as f32) * unit_scale,
        flags,
    }
}
fn char_at_local(text: &str, local_cluster: usize) -> Option<char> {
    text.get(local_cluster..)
        .and_then(|rest| rest.chars().next())
}
fn ascii_grapheme_start(bytes: &[u8], local: usize) -> bool {
    local <= bytes.len()
        && (bytes.get(local) != Some(&b'\n') || local == 0 || bytes[local - 1] != b'\r')
}
pub(super) fn is_word_space(ch: Option<char>) -> bool {
    matches!(ch, Some(' ' | '\u{00a0}'))
}
pub(super) fn is_spacing_skippable(ch: char) -> bool {
    if CodePointSetData::new::<DefaultIgnorableCodePoint>().contains(ch) {
        return true;
    }
    matches!(
        CodePointMapData::<GeneralCategory>::new().get(ch),
        GeneralCategory::NonspacingMark
            | GeneralCategory::EnclosingMark
            | GeneralCategory::Format
            | GeneralCategory::Control
    )
}
pub(super) fn scale_glyphs(glyphs: &mut [ShapedGlyph], params: ShapeRunParams<'_>) -> f32 {
    let spacing_on = params.letter_spacing != 0.0 || params.word_spacing != 0.0;
    let ascii = params.letter_spacing != 0.0 && params.text.is_ascii();
    let grapheme_starts = if params.letter_spacing != 0.0 && !ascii {
        Some(grapheme_boundaries(params.text))
    } else {
        None
    };
    let bytes = params.text.as_bytes();
    let mut advance = 0.0;
    let mut last_cluster: Option<u32> = None;
    for glyph in glyphs {
        let mut spacing = 0.0;
        if spacing_on {
            let local_cluster = glyph.cluster.saturating_sub(params.source_offset);
            let ch = char_at_local(params.text, local_cluster as usize);
            let is_new_cluster = last_cluster != Some(glyph.cluster);
            if is_new_cluster {
                last_cluster = Some(glyph.cluster);
            }
            let is_grapheme_start = if let Some(starts) = grapheme_starts.as_ref() {
                starts.binary_search(&local_cluster).is_ok()
            } else if params.letter_spacing != 0.0 {
                ascii_grapheme_start(bytes, local_cluster as usize)
            } else {
                true
            };
            if is_new_cluster && is_grapheme_start && ch.is_none_or(|c| !is_spacing_skippable(c)) {
                spacing = params.letter_spacing;
                if is_word_space(ch) {
                    spacing += params.word_spacing;
                }
            }
        }
        glyph.x_advance *= params.font_size_px;
        glyph.y_advance *= params.font_size_px;
        glyph.x_offset *= params.font_size_px;
        glyph.y_offset *= params.font_size_px;
        if params.is_vertical {
            glyph.y_advance += spacing;
        } else {
            glyph.x_advance += spacing;
        }
        advance += primary_advance(glyph, params.is_vertical);
    }
    advance
}
pub(super) fn primary_advance(glyph: &ShapedGlyph, is_vertical: bool) -> f32 {
    if is_vertical {
        glyph.y_advance
    } else {
        glyph.x_advance
    }
}
pub(super) fn build_run(
    params: ShapeRunParams<'_>,
    glyph_start: u32,
    advance: f32,
    out: &ShapedBuffer,
) -> ShapedRun {
    let glyph_end = u32::try_from(out.glyphs.len()).unwrap_or(u32::MAX);
    ShapedRun {
        font_id: params.font_id,
        font_size_px: params.font_size_px,
        glyph_start,
        glyph_len: glyph_end.saturating_sub(glyph_start),
        source_start: params.source_offset,
        source_end: params
            .source_offset
            .saturating_add(u32::try_from(params.text.len()).unwrap_or(u32::MAX)),
        advance,
        is_rtl: params.is_rtl,
        is_vertical: params.is_vertical,
    }
}
