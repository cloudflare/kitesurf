// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HarfRust shaping with flat glyph storage and a bounded word cache.

mod ascii_fast_path;
mod cache;
mod caps;
mod context;
mod fallback;
mod run;

use std::mem::size_of;

use cache::{
    AsciiHot, AsciiSlot, BaseAxes, FontKey, PairKey, PlanKey, WordShapeCache, has_font_data,
    word_shape_flags,
};
#[cfg(test)]
use cache::reserve_glyphs;
#[cfg(test)]
use cache::WordShapeKey;
use fallback::measure_fallback_advance;
use harfrust::{
    shape, Buffer, Direction, Feature, Font, Language, ShapeOptions, ShapePlan, ShaperFont, Tag,
};
use icu_properties::props::ExtendedPictographic;
use icu_properties::CodePointSetData;
use rustc_hash::FxHashMap;
use run::MeasureOpts;
#[cfg(test)]
use run::build_unit_glyph;
use run::primary_advance;
use smallvec::SmallVec;

pub use run::{
    CapsMode, ShapeContext, ShapeFeatures, ShapeRunOptions, ShapeRunParams, ShapedBuffer,
    ShapedGlyph, ShapedRun,
};

/// Default cap on cached word shapes across all font buckets.
pub const DEFAULT_MAX_CACHE_ENTRIES: usize = 8192;

const PLAN_CACHE_MAX_ENTRIES: usize = 64;
const ASCII_TABLE_CACHE_MAX: usize = 16;
const CACHEABLE_WORD_MAX_BYTES: usize = 64;
const PAIR_CACHE_MAX_ENTRIES: usize = 2048;
const FLAG_UNSAFE_TO_BREAK: u8 = 0x01;
const FALLBACK_ADVANCE_RATIO: f32 = 0.6;
const FALLBACK_WIDE_RATIO: f32 = 1.0;
const FALLBACK_HALF_RATIO: f32 = 0.5;
// GSUB can multiply glyphs up to 512 times per input glyph (harfrust Buffer::MAX_LEN_FACTOR).
const GLYPH_INFLATION_FACTOR: usize = 8;
const GLYPH_INFLATION_SLACK: usize = 64;
const WORD_KEY_MIX: u64 = 0x517c_c1b7_2722_0a95;
const DEFAULT_WEIGHT: f32 = 400.0;
const KERN_TAG: Tag = Tag::new(b"kern");
const LIGA_TAG: Tag = Tag::new(b"liga");
const CLIG_TAG: Tag = Tag::new(b"clig");
const WGHT_TAG: Tag = Tag::new(b"wght");
const OPSZ_TAG: Tag = Tag::new(b"opsz");
const SMCP_TAG: Tag = Tag::new(b"smcp");
const C2SC_TAG: Tag = Tag::new(b"c2sc");
const PCAP_TAG: Tag = Tag::new(b"pcap");
const C2PC_TAG: Tag = Tag::new(b"c2pc");
const UNIC_TAG: Tag = Tag::new(b"unic");
const TITL_TAG: Tag = Tag::new(b"titl");
const CONTEXT_KEY_TAG: u64 = 0xc0de_c0de_0000_0000;
const SYNTHETIC_CAPS_SCALE: f32 = 0.7;
const _: () = assert!(size_of::<ShapedGlyph>() <= 28);

/// Whether a cluster asks for emoji presentation: VS16, or an emoji sequence that needs it.
pub fn emoji_presentation_for_text(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    let base = text.chars().next().unwrap_or('\0');
    let mut has_vs15 = false;
    let mut has_vs16 = false;
    let mut has_zwj = false;
    let mut has_modifier = false;
    let mut has_keycap = false;
    let mut regional = 0usize;
    for ch in text.chars() {
        match ch {
            '\u{FE0E}' => has_vs15 = true,
            '\u{FE0F}' => has_vs16 = true,
            '\u{200D}' => has_zwj = true,
            '\u{20E3}' => has_keycap = true,
            '\u{1F3FB}'..='\u{1F3FF}' => has_modifier = true,
            '\u{1F1E6}'..='\u{1F1FF}' => regional = (regional + 1).min(2),
            _ => {}
        }
    }
    if has_vs15 {
        return false;
    }
    has_vs16
        || has_keycap
        || has_modifier
        || regional == 2
        || (has_zwj && CodePointSetData::new::<ExtendedPictographic>().contains(base))
}

struct BaseFontEntry {
    font: Option<Font>,
    has_wght: bool,
    has_opsz: bool,
}

/// Stateful text shaper with a bounded global word-shape cache.
pub struct Shaper {
    cache: WordShapeCache,
    buffer: Buffer,
    base_font_cache: FxHashMap<(u32, u32, u32), BaseFontEntry>,
    /// Variation axes of the last base font asked for, with the key they belong to.
    base_axes: Option<BaseAxes>,
    font_cache: FxHashMap<FontKey, Font>,
    last_font: Option<(FontKey, u16)>,
    /// The face and table of the last ASCII run, so the next run of it skips the lookups.
    ascii_last: Option<AsciiHot>,
    plan_cache: FxHashMap<PlanKey, ShapePlan>,
    pair_cache: FxHashMap<PairKey, bool>,
    ascii_tables: Vec<AsciiSlot>,
    ascii_last_slot: usize,
    #[cfg(test)]
    ascii_disabled: bool,
    #[cfg(test)]
    ascii_slow_lookups: u64,
    #[cfg(test)]
    space_pair_lookups: u64,
    ascii_hits: u64,
    context_text: String,
    context_runs: u64,
}

impl std::fmt::Debug for Shaper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shaper")
            .field("cache_len", &self.cache.entries.len())
            .field("cached_fonts", &self.font_cache.len())
            .field("cached_plans", &self.plan_cache.len())
            .finish()
    }
}

impl Default for Shaper {
    fn default() -> Self {
        Self::new()
    }
}

impl Shaper {
    /// Create a shaper with the default global cache cap.
    pub fn new() -> Self {
        Self::with_cache_cap(DEFAULT_MAX_CACHE_ENTRIES)
    }

    /// Create a shaper with an explicit global cache entry cap.
    pub fn with_cache_cap(max_entries: usize) -> Self {
        Self {
            cache: WordShapeCache::new(max_entries),
            buffer: Buffer::new(),
            base_font_cache: FxHashMap::default(),
            base_axes: None,
            font_cache: FxHashMap::default(),
            last_font: None,
            ascii_last: None,
            plan_cache: FxHashMap::default(),
            pair_cache: FxHashMap::default(),
            ascii_tables: Vec::new(),
            ascii_last_slot: 0,
            #[cfg(test)]
            ascii_disabled: false,
            #[cfg(test)]
            ascii_slow_lookups: 0,
            #[cfg(test)]
            space_pair_lookups: 0,
            ascii_hits: 0,
            context_text: String::new(),
            context_runs: 0,
        }
    }

    /// Give back the memory that the caches and shaping buffer do not use. Call it after a layout.
    pub fn release_spare(&mut self) {
        self.cache.release_spare();
        self.buffer = Buffer::new();
        self.context_text = String::new();
    }

    /// Whether two adjacent graphemes shape differently together than apart under `params`.
    /// Only single scalars get a cached verdict; a longer grapheme counts as interacting.
    pub fn graphemes_interact(
        &mut self,
        params: ShapeRunParams<'_>,
        first: &str,
        second: &str,
    ) -> bool {
        if !has_font_data(&params) {
            return false;
        }
        let (Some(lead), Some(trail)) = (single_char(first), single_char(second)) else {
            return true;
        };
        let key = PairKey {
            font_id: params.font_id,
            font_generation: params.font_generation,
            first: lead,
            second: trail,
            variation: self.variation_key(&params),
            flags: word_shape_flags(&params),
        };
        if let Some(&interacts) = self.pair_cache.get(&key) {
            return interacts;
        }
        let interacts = self.shapes_differently_joined(&params, first, second);
        if self.pair_cache.len() >= PAIR_CACHE_MAX_ENTRIES {
            self.pair_cache.clear();
        }
        self.pair_cache.insert(key, interacts);
        interacts
    }

    fn shapes_differently_joined(
        &mut self,
        params: &ShapeRunParams<'_>,
        first: &str,
        second: &str,
    ) -> bool {
        let features = ShapeFeatures::default();
        let text = [first, second].concat();
        let mut joined = ShapedBuffer::default();
        let whole = ShapeRunParams {
            text: &text,
            source_offset: 0,
            ..*params
        };
        self.shape_unit_glyphs(&whole, &features, &mut joined);
        let split = u32::try_from(first.len()).unwrap_or(u32::MAX);
        let mut halves = [(first, 0), (second, split)];
        if params.is_rtl {
            halves.reverse();
        }
        let mut apart = ShapedBuffer::default();
        for (text, source_offset) in halves {
            let half = ShapeRunParams {
                text,
                source_offset,
                ..*params
            };
            self.shape_unit_glyphs(&half, &features, &mut apart);
        }
        for glyph in joined.glyphs.iter_mut().chain(&mut apart.glyphs) {
            glyph.flags = 0;
        }
        joined.glyphs != apart.glyphs
    }

    /// Measure a run between `context` text with extra OpenType features.
    pub fn measure_run_advance_in_context_with_features(
        &mut self,
        params: ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        trim_local_offset: usize,
        known_single_word: bool,
        features: &ShapeFeatures,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        let opts = MeasureOpts {
            context,
            known_single_word,
        };
        self.measure(params, features, trim_local_offset, opts, scratch)
    }

    /// The one measurement path: optional context, optional caps synthesis, optional cache.
    fn measure(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim_local_offset: usize,
        opts: MeasureOpts<'_>,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        let resolved = self.resolve_caps_features(&params, features);
        let features = resolved.as_ref().unwrap_or(features);
        let synthesizes = features.caps != CapsMode::Normal
            && self.caps_synthesis_targets_for(&params, features).is_some();
        let use_context = !synthesizes
            && !opts.context.is_empty()
            && !params.text.is_empty()
            && has_font_data(&params);
        if !use_context {
            return self.measure_split(params, features, trim_local_offset, opts, scratch);
        }
        let joined = self.join_context(params.text, opts.context);
        let trim = trim_local_offset.min(params.text.len());
        let measured = self.measure_joined(params, opts.context, &joined, trim, features, scratch);
        self.context_text = joined;
        measured
    }

    /// Measure a run with no context: synthetic caps first, then the plain split path.
    fn measure_split(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim_local_offset: usize,
        opts: MeasureOpts<'_>,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        if features.caps != CapsMode::Normal {
            if let Some(measured) = self.measure_synthetic_caps(
                params,
                features,
                trim_local_offset,
                opts.known_single_word,
                scratch,
            ) {
                return measured;
            }
        }
        self.measure_plain(
            params,
            features,
            trim_local_offset,
            opts.known_single_word,
            scratch,
        )
    }

    /// Measure one plain run: fallback metrics, the ASCII table, then the word cache.
    fn measure_plain(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim_local_offset: usize,
        known_single_word: bool,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        if !has_font_data(&params) {
            return measure_fallback_advance(&params, trim_local_offset);
        }
        if let Some(measured) =
            self.measure_ascii_direct(&params, features, trim_local_offset, known_single_word)
        {
            return measured;
        }
        let Some((key, variation)) = self.cache_entry_params(&params, features, known_single_word)
        else {
            return self.measure_uncached_advance(params, features, trim_local_offset, scratch);
        };
        if let Some(entry) = self.cache.lookup(key, &params, variation) {
            self.cache.hits = self.cache.hits.saturating_add(1);
            let unit_trailing = if trim_local_offset >= params.text.len() {
                0.0
            } else {
                self.cache
                    .trailing_advance(entry, trim_local_offset, params.is_vertical)
            };
            let scale = params.font_size_px;
            return (entry.advance * scale, unit_trailing * scale);
        }
        self.cache.misses = self.cache.misses.saturating_add(1);
        let mark = scratch.glyphs.len();
        let run_mark = scratch.runs.len();
        let unit_advance = self.shape_unit_glyphs(&params, features, scratch);
        let unit_trailing = trailing_unit_advance(
            &scratch.glyphs[mark..],
            params.source_offset,
            trim_local_offset,
            params.text.len(),
            params.is_vertical,
        );
        let added = scratch.glyphs.get(mark..).unwrap_or(&[]);
        self.cache
            .insert(key, &params, added, unit_advance, variation);
        scratch.glyphs.truncate(mark);
        scratch.runs.truncate(run_mark);
        let scale = params.font_size_px;
        (unit_advance * scale, unit_trailing * scale)
    }

    /// Release cached word shapes and shaping scratch allocations.
    pub fn release_scratch(&mut self) {
        self.cache.clear();
        self.plan_cache.clear();
        self.font_cache.clear();
        self.last_font = None;
        self.ascii_last = None;
        self.base_font_cache.clear();
        self.base_axes = None;
        self.buffer = Buffer::new();
        self.pair_cache = FxHashMap::default();
        self.ascii_tables.clear();
        self.ascii_last_slot = 0;
        self.context_text = String::new();
    }

    /// Return the number of word-shape cache hits and ASCII fast-path hits.
    pub fn cache_hits(&self) -> u64 {
        self.cache.hits.saturating_add(self.ascii_hits)
    }
    /// Return the number of word-shape cache misses.
    pub fn cache_misses(&self) -> u64 {
        self.cache.misses
    }
    /// Return the number of runs shaped or measured between neighbouring text.
    pub fn context_runs(&self) -> u64 {
        self.context_runs
    }

    #[cfg(test)]
    #[inline]
    fn cache_key_for(&mut self, params: &ShapeRunParams<'_>) -> Option<WordShapeKey> {
        self.cache_key_for_inner(params, false)
    }

    #[cfg(test)]
    #[inline]
    fn cache_key_for_inner(
        &mut self,
        params: &ShapeRunParams<'_>,
        known_single_word: bool,
    ) -> Option<WordShapeKey> {
        self.cache_entry_params(params, &ShapeFeatures::default(), known_single_word)
            .map(|(key, _)| key)
    }

    #[cfg(test)]
    #[inline]
    fn cache_key_for_features(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
    ) -> Option<WordShapeKey> {
        self.cache_entry_params(params, features, false)
            .map(|(key, _)| key)
    }

    fn base_font_for(&mut self, params: &ShapeRunParams<'_>) -> &BaseFontEntry {
        let key = (params.font_id, params.font_generation, params.face_index);
        if !self.base_font_cache.contains_key(&key) {
            if self.base_font_cache.len() >= 16 {
                self.base_font_cache.clear();
                self.base_axes = None;
                self.font_cache.clear();
                self.last_font = None;
                self.ascii_last = None;
            }
            let source: harfrust::font::Source = match params.font_blob {
                Some(blob) => {
                    let (data, _) = blob.clone().into_raw_parts();
                    harfrust::font::Blob::Shared(data).into()
                }
                None => params.font_bytes.to_vec().into(),
            };
            let entry = match Font::new(source, params.face_index) {
                Some(font) => {
                    let axes = font.axes();
                    let has_wght = axes.get_by_tag(WGHT_TAG).is_some();
                    let has_opsz = axes.get_by_tag(OPSZ_TAG).is_some();
                    BaseFontEntry {
                        font: Some(font),
                        has_wght,
                        has_opsz,
                    }
                }
                None => BaseFontEntry {
                    font: None,
                    has_wght: false,
                    has_opsz: false,
                },
            };
            self.base_font_cache.insert(key, entry);
        }
        self.base_font_cache
            .get(&key)
            .expect("base font cache entry")
    }

    fn variation_key(&mut self, params: &ShapeRunParams<'_>) -> u64 {
        if !has_font_data(params) {
            return 0;
        }
        let key = (params.font_id, params.font_generation, params.face_index);
        let (has_wght, has_opsz) = match self.base_axes {
            Some((last, has_wght, has_opsz, _)) if last == key => (has_wght, has_opsz),
            _ => {
                let entry = self.base_font_for(params);
                let axes = (entry.has_wght, entry.has_opsz);
                let has_base = entry.font.is_some();
                self.base_axes = Some((key, axes.0, axes.1, has_base));
                axes
            }
        };
        variation_key_for(params, has_wght, has_opsz)
    }

    /// Resolve the varied font instance for the run and its units per em.
    fn font_instance(&mut self, params: &ShapeRunParams<'_>) -> Option<(FontKey, u16)> {
        if !has_font_data(params) {
            return None;
        }
        let base_key = (params.font_id, params.font_generation, params.face_index);
        let (has_wght, has_opsz, has_base) = match self.base_axes {
            Some((last, has_wght, has_opsz, has_base)) if last == base_key => {
                (has_wght, has_opsz, has_base)
            }
            _ => {
                let entry = self.base_font_for(params);
                let axes = (entry.has_wght, entry.has_opsz, entry.font.is_some());
                self.base_axes = Some((base_key, axes.0, axes.1, axes.2));
                axes
            }
        };
        if !has_base {
            return None;
        }
        let variation = variation_key_for(params, has_wght, has_opsz);
        let font_key: FontKey = (
            params.font_id,
            params.font_generation,
            params.face_index,
            variation,
        );
        if let Some((last, units)) = self.last_font {
            if last == font_key {
                return Some((font_key, units));
            }
        }
        if let Some(font) = self.font_cache.get(&font_key) {
            let units = font.units_per_em();
            self.last_font = Some((font_key, units));
            return Some((font_key, units));
        }
        if self.font_cache.len() >= 16 {
            self.font_cache.clear();
            self.last_font = None;
            self.ascii_last = None;
        }
        let base = self
            .base_font_cache
            .get(&base_key)
            .and_then(|entry| entry.font.as_ref())?;
        let instance = apply_variations(base, params, has_wght, has_opsz);
        let units = instance.units_per_em();
        self.font_cache.insert(font_key, instance);
        self.last_font = Some((font_key, units));
        Some((font_key, units))
    }
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

fn direction_code(direction: Direction) -> u8 {
    match direction {
        Direction::Invalid => 0,
        Direction::LeftToRight => 1,
        Direction::RightToLeft => 2,
        Direction::TopToBottom => 3,
        Direction::BottomToTop => 4,
    }
}

fn shape_with_cached_plan(
    font: &Font,
    buffer: &mut Buffer,
    plan_cache: &mut FxHashMap<PlanKey, ShapePlan>,
    params: &ShapeRunParams<'_>,
    extra: &ShapeFeatures,
    variation: u64,
) -> bool {
    buffer.clear();
    buffer.push_str(params.text);
    // Vertical text is shaped like horizontal text, and paint rotates the whole run.
    buffer.set_direction(if params.is_rtl {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    });
    let language = extra.language.as_deref().and_then(Language::new);
    if let Some(language) = language.clone() {
        buffer.set_language(Some(language));
    }
    buffer.guess_segment_properties();
    let direction = buffer.direction();
    let script = buffer.script();
    let key: PlanKey = (
        params.font_id,
        params.font_generation,
        params.face_index,
        direction_code(direction),
        script.map(|s| u32::from_be_bytes(s.tag().to_be_bytes())),
        word_shape_flags(params),
        variation,
        features_key(extra),
    );
    let features = shape_features(params, extra);
    if !plan_cache.contains_key(&key) {
        if plan_cache.len() >= PLAN_CACHE_MAX_ENTRIES {
            plan_cache.clear();
        }
        let plan = ShapePlan::new(font, direction, script, language.as_ref(), &features);
        plan_cache.insert(key, plan);
    }
    let Some(plan) = plan_cache.get(&key) else {
        return false;
    };
    let shaper_font = ShaperFont::new(font);
    shape(
        &shaper_font,
        buffer,
        ShapeOptions::new().plan(Some(plan)).features(&features),
    )
    .is_ok()
}

fn features_key(features: &ShapeFeatures) -> u64 {
    let packed = caps_mode_code(features.caps)
        | (u64::from(features.synthetic_caps) << 4)
        | (u64::from(features.small_caps) << 5)
        | (u64::from(features.unicase_small_caps) << 6);
    let mut hash = packed.wrapping_mul(WORD_KEY_MIX);
    if let Some(language) = features
        .language
        .as_deref()
        .filter(|tag| tag.len() <= crate::fonts::LANGUAGE_TAG_BUF_BYTES)
    {
        for &byte in language.as_bytes() {
            hash = (hash.rotate_left(5) ^ u64::from(byte)).wrapping_mul(WORD_KEY_MIX);
        }
        hash = (hash.rotate_left(5) ^ 0xff).wrapping_mul(WORD_KEY_MIX);
    }
    for &(tag, value) in features.extra_features.iter() {
        let tag_word = u64::from(u32::from_be_bytes(tag));
        hash = (hash.rotate_left(5) ^ tag_word).wrapping_mul(WORD_KEY_MIX);
        hash = (hash.rotate_left(5) ^ u64::from(value)).wrapping_mul(WORD_KEY_MIX);
    }
    hash
}

fn shape_features(params: &ShapeRunParams<'_>, extra: &ShapeFeatures) -> SmallVec<[Feature; 8]> {
    let mut features = SmallVec::new();
    if !params.options.kerning {
        features.push(Feature::new(KERN_TAG, 0, ..));
    }
    if !params.options.ligatures || params.letter_spacing != 0.0 {
        features.push(Feature::new(LIGA_TAG, 0, ..));
        features.push(Feature::new(CLIG_TAG, 0, ..));
    }
    if extra.small_caps {
        features.push(Feature::new(SMCP_TAG, 1, ..));
    }
    match extra.caps {
        CapsMode::Normal => {}
        CapsMode::SmallCaps => features.push(Feature::new(SMCP_TAG, 1, ..)),
        CapsMode::AllSmallCaps => {
            features.push(Feature::new(SMCP_TAG, 1, ..));
            features.push(Feature::new(C2SC_TAG, 1, ..));
        }
        CapsMode::PetiteCaps => features.push(Feature::new(PCAP_TAG, 1, ..)),
        CapsMode::AllPetiteCaps => {
            features.push(Feature::new(PCAP_TAG, 1, ..));
            features.push(Feature::new(C2PC_TAG, 1, ..));
        }
        CapsMode::Unicase if !extra.unicase_small_caps => {
            features.push(Feature::new(UNIC_TAG, 1, ..))
        }
        CapsMode::Unicase => {}
        CapsMode::TitlingCaps => features.push(Feature::new(TITL_TAG, 1, ..)),
    }
    for &(tag, value) in extra.extra_features.iter() {
        features.push(Feature::new(Tag::new(&tag), value, ..));
    }
    features
}

fn caps_mode_code(caps: CapsMode) -> u64 {
    match caps {
        CapsMode::Normal => 0,
        CapsMode::SmallCaps => 1,
        CapsMode::AllSmallCaps => 2,
        CapsMode::PetiteCaps => 3,
        CapsMode::AllPetiteCaps => 4,
        CapsMode::Unicase => 5,
        CapsMode::TitlingCaps => 6,
    }
}

fn apply_variations(
    font: &Font,
    params: &ShapeRunParams<'_>,
    has_wght: bool,
    has_opsz: bool,
) -> Font {
    let mut variations: SmallVec<[(Tag, f32); 2]> = SmallVec::new();
    if has_wght && params.options.weight.is_finite() {
        variations.push((WGHT_TAG, params.options.weight));
    }
    if has_opsz && params.options.optical_size && params.font_size_px.is_finite() {
        variations.push((OPSZ_TAG, params.font_size_px));
    }
    if variations.is_empty() {
        return font.clone();
    }
    font.instance_builder().variations(variations).build()
}

fn variation_key_for(params: &ShapeRunParams<'_>, has_wght: bool, has_opsz: bool) -> u64 {
    if !has_wght && !has_opsz {
        return 0;
    }
    let weight_bits = if has_wght {
        let weight = if params.options.weight.is_finite() {
            params.options.weight
        } else {
            DEFAULT_WEIGHT
        };
        weight.to_bits()
    } else {
        0
    };
    let opsz_bits = if has_opsz && params.options.optical_size && params.font_size_px.is_finite() {
        params.font_size_px.to_bits()
    } else {
        0
    };
    (u64::from(weight_bits) << 32) | u64::from(opsz_bits)
}

#[inline]
fn contains_whitespace(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b >= 0x80 {
            return text.chars().any(char::is_whitespace);
        }
        if matches!(b, b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r') {
            return true;
        }
        i += 1;
    }
    false
}

fn trailing_unit_advance(
    glyphs: &[ShapedGlyph],
    source_offset: u32,
    trim_local_offset: usize,
    text_len: usize,
    is_vertical: bool,
) -> f32 {
    if trim_local_offset >= text_len {
        return 0.0;
    }
    let trim_abs =
        source_offset.saturating_add(u32::try_from(trim_local_offset).unwrap_or(u32::MAX));
    glyphs
        .iter()
        .filter(|glyph| glyph.cluster >= trim_abs)
        .map(|glyph| primary_advance(glyph, is_vertical))
        .sum()
}

#[cfg(test)]
mod tests;
