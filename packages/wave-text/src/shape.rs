// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HarfRust shaping with flat glyph storage and a bounded word cache.

use std::mem::size_of;

use crate::ascii_shape::{AsciiKey, AsciiTable, ASCII_MAX, ASCII_MIN, PAIR_NEW, PAIR_SLOW};
use crate::bidi_segment::grapheme_boundaries;
use crate::set_assoc_cache::SetAssocCache;
use harfrust::{
    shape, Buffer, Direction, Feature, Font, GlyphInfo, GlyphPosition, Language, ShapeOptions,
    ShapePlan, ShaperFont, Tag,
};
use icu_properties::props::{
    DefaultIgnorableCodePoint, EastAsianWidth, ExtendedPictographic, GeneralCategory,
};
use icu_properties::{CodePointMapData, CodePointSetData};
use linebender_resource_handle::Blob;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use unicode_segmentation::UnicodeSegmentation;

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
    fn is_empty(&self) -> bool {
        self.before.is_empty() && self.after.is_empty()
    }
}

/// What one measurement asks of the shaper besides the run itself.
#[derive(Clone, Copy, Default)]
struct MeasureOpts<'a> {
    context: ShapeContext<'a>,
    known_single_word: bool,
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

type WordShapeKey = u64;
type FontKey = (u32, u32, u32, u64);
type PlanKey = (u32, u32, u32, u8, Option<u32>, u8, u64, u64);
type BaseAxes = ((u32, u32, u32), bool, bool, bool);

/// One per-face ASCII table slot, keyed by font identity and variation.
struct AsciiSlot {
    key: AsciiKey,
    table: Option<AsciiTable>,
}

/// The inputs and result of the last ASCII table lookup: the face, its variation inputs, and
/// the table slot they resolved to.
#[derive(Clone, Copy)]
struct AsciiHot {
    font_id: u32,
    font_generation: u32,
    face_index: u32,
    weight_bits: u32,
    size_bits: u32,
    optical_size: bool,
    key: AsciiKey,
    units: u16,
    slot: usize,
}

impl AsciiHot {
    #[inline]
    fn matches(&self, params: &ShapeRunParams<'_>) -> bool {
        self.font_id == params.font_id
            && self.font_generation == params.font_generation
            && self.face_index == params.face_index
            && self.weight_bits == params.options.weight.to_bits()
            && self.size_bits == params.font_size_px.to_bits()
            && self.optical_size == params.options.optical_size
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PairKey {
    font_id: u32,
    font_generation: u32,
    first: char,
    second: char,
    variation: u64,
    flags: u8,
}

#[derive(Clone, Copy, Debug, Default)]
struct WordShapeEntry {
    variation_key: u64,
    features_key: u64,
    word_start: u32,
    glyph_start: u32,
    font_id: u32,
    font_generation: u32,
    advance: f32,
    /// Word length in bits 0..8, glyph length in bits 8..24, flags in bits 24..32.
    packed: u32,
}
const _: () = assert!(size_of::<WordShapeEntry>() <= 40);

impl WordShapeEntry {
    #[inline]
    fn word_len(self) -> usize {
        (self.packed & 0xff) as usize
    }

    #[inline]
    fn glyph_len(self) -> usize {
        ((self.packed >> 8) & 0xffff) as usize
    }

    #[inline]
    fn flags(self) -> u8 {
        ((self.packed >> 24) & 0x0f) as u8
    }

    #[inline]
    fn is_full(self) -> bool {
        (self.packed >> 24) & u32::from(FLAG_FULL_GLYPHS) != 0
    }
}

#[inline]
fn has_font_data(params: &ShapeRunParams<'_>) -> bool {
    !params.font_bytes.is_empty() || params.font_blob.is_some()
}

/// Whether `features` equals `ShapeFeatures::default()`, without building one to compare.
#[inline]
fn features_are_default(features: &ShapeFeatures) -> bool {
    features.caps == CapsMode::Normal
        && !features.small_caps
        && !features.unicase_small_caps
        && !features.synthetic_caps
        && features.extra_features.is_empty()
        && features.language.is_none()
}

/// Whether every byte is printable ASCII (`0x20..=0x7E`), eight bytes at a time.
#[inline]
fn ascii_printable(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let (chunks, rest) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        if word & 0x8080_8080_8080_8080 != 0 {
            return false;
        }
        let low = word & 0x6060_6060_6060_6060;
        if low.wrapping_sub(0x0101_0101_0101_0101) & !low & 0x8080_8080_8080_8080 != 0 {
            return false;
        }
        let del = word ^ 0x7F7F_7F7F_7F7F_7F7F;
        if del.wrapping_sub(0x0101_0101_0101_0101) & !del & 0x8080_8080_8080_8080 != 0 {
            return false;
        }
    }
    rest.iter()
        .all(|&byte| (ASCII_MIN..=ASCII_MAX).contains(&byte))
}

#[inline]
fn word_shape_flags(params: &ShapeRunParams<'_>) -> u8 {
    let mut flags = u8::from(params.is_rtl) | (u8::from(params.is_vertical) << 1);
    if params.options.kerning {
        flags |= 0x04;
    }
    if params.options.ligatures && params.letter_spacing == 0.0 {
        flags |= 0x08;
    }
    flags
}

/// Bit 4 of the entry's flags byte: the glyphs live in the full-size buffer.
const FLAG_FULL_GLYPHS: u8 = 0x10;
const COMPACT_STEP: usize = 4096;
const FULL_STEP: usize = 1024;
/// Bits of the -0.0 that `build_unit_glyph` gives a glyph with no vertical offset.
const NEG_ZERO_BITS: u32 = 0x8000_0000;

/// A glyph with no offsets and no vertical advance, in 8 bytes: id, cluster, flags, advance.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct CompactGlyph {
    glyph_id: u16,
    cluster: u8,
    flags: u8,
    advance: f32,
}
const _: () = assert!(size_of::<CompactGlyph>() == 8);

impl CompactGlyph {
    /// Only glyphs whose zero fields hold exactly the zeros `build_unit_glyph` writes fit.
    #[inline]
    fn from_glyph(glyph: &ShapedGlyph) -> Option<Self> {
        let zeros = glyph.y_advance.to_bits() == 0
            && glyph.x_offset.to_bits() == 0
            && glyph.y_offset.to_bits() == NEG_ZERO_BITS;
        if !zeros {
            return None;
        }
        Some(Self {
            glyph_id: u16::try_from(glyph.glyph_id).ok()?,
            cluster: u8::try_from(glyph.cluster).ok()?,
            flags: glyph.flags,
            advance: glyph.x_advance,
        })
    }

    #[inline]
    fn to_glyph(self) -> ShapedGlyph {
        ShapedGlyph {
            glyph_id: u32::from(self.glyph_id),
            cluster: u32::from(self.cluster),
            x_advance: self.advance,
            y_offset: f32::from_bits(NEG_ZERO_BITS),
            flags: self.flags,
            ..ShapedGlyph::default()
        }
    }
}

/// Grow `buf` in fixed steps so capacity follows use and never overshoots `cap`.
fn grow_steps<T>(buf: &mut Vec<T>, extra: usize, step: usize, cap: usize) {
    let need = buf.len() + extra;
    if need > buf.capacity() {
        let target = (buf.capacity() + step).max(need).min(cap.max(need));
        buf.reserve_exact(target - buf.len());
    }
}

/// Reserve room for `extra` glyphs without doubling the buffer of a long run.
fn reserve_glyphs(glyphs: &mut Vec<ShapedGlyph>, extra: usize) {
    const QUARTER_FROM: usize = 4096;
    if glyphs.capacity() - glyphs.len() >= extra {
        return;
    }
    if glyphs.len() < QUARTER_FROM {
        glyphs.reserve(extra);
    } else {
        glyphs.reserve_exact(extra.max(glyphs.len() / 4));
    }
}

#[derive(Debug)]
struct WordShapeCache {
    entries: SetAssocCache<WordShapeEntry>,
    word_buf: String,
    glyph_buf: Vec<CompactGlyph>,
    full_glyphs: Vec<ShapedGlyph>,
    max_entries: usize,
    hits: u64,
    misses: u64,
}

impl WordShapeCache {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: SetAssocCache::new(max_entries),
            word_buf: String::new(),
            glyph_buf: Vec::new(),
            full_glyphs: Vec::new(),
            max_entries,
            hits: 0,
            misses: 0,
        }
    }

    /// Append the word's glyphs to `out`, scaled and shifted by the run offset. Cached sizes
    /// are positive, so a compact glyph's zero fields keep their bits without scaling.
    fn append_cached(
        &self,
        entry: WordShapeEntry,
        out: &mut ShapedBuffer,
        params: ShapeRunParams<'_>,
    ) -> f32 {
        let start = entry.glyph_start as usize;
        let end = start.saturating_add(entry.glyph_len());
        let (scale, offset) = (params.font_size_px, params.source_offset);
        let vertical = params.is_vertical;
        let mut advance = 0.0;
        if entry.is_full() {
            let slice = self.full_glyphs.get(start..end).unwrap_or(&[]);
            reserve_glyphs(&mut out.glyphs, slice.len());
            for glyph in slice {
                let mut copy = *glyph;
                copy.cluster = copy.cluster.saturating_add(offset);
                copy.x_advance *= scale;
                copy.y_advance *= scale;
                copy.x_offset *= scale;
                copy.y_offset *= scale;
                advance += if vertical {
                    copy.y_advance
                } else {
                    copy.x_advance
                };
                out.glyphs.push(copy);
            }
            return advance;
        }
        let slice = self.glyph_buf.get(start..end).unwrap_or(&[]);
        reserve_glyphs(&mut out.glyphs, slice.len());
        for glyph in slice {
            let mut copy = glyph.to_glyph();
            copy.cluster = copy.cluster.saturating_add(offset);
            copy.x_advance *= scale;
            advance += if vertical {
                copy.y_advance
            } else {
                copy.x_advance
            };
            out.glyphs.push(copy);
        }
        advance
    }

    /// Sum the unit advance of the entry's glyphs at or after `trim_local`.
    fn trailing_advance(&self, entry: WordShapeEntry, trim_local: usize, is_vertical: bool) -> f32 {
        let start = entry.glyph_start as usize;
        let end = start.saturating_add(entry.glyph_len());
        let mut total = 0.0;
        if entry.is_full() {
            for glyph in self.full_glyphs.get(start..end).unwrap_or(&[]) {
                if glyph.cluster as usize >= trim_local {
                    total += primary_advance(glyph, is_vertical);
                }
            }
            return total;
        }
        for glyph in self.glyph_buf.get(start..end).unwrap_or(&[]) {
            if !is_vertical && usize::from(glyph.cluster) >= trim_local {
                total += glyph.advance;
            }
        }
        total
    }

    /// Push `glyphs` packed with clusters rebased onto the word; false if one does not fit.
    fn push_compact(&mut self, glyphs: &[ShapedGlyph], source_offset: u32) -> bool {
        for glyph in glyphs {
            let mut local = *glyph;
            local.cluster = local.cluster.saturating_sub(source_offset);
            let Some(packed) = CompactGlyph::from_glyph(&local) else {
                return false;
            };
            self.glyph_buf.push(packed);
        }
        true
    }

    #[inline]
    fn lookup(
        &mut self,
        key: WordShapeKey,
        params: &ShapeRunParams<'_>,
        variation: (u64, u64),
    ) -> Option<WordShapeEntry> {
        let flags = word_shape_flags(params);
        let word_buf = &self.word_buf;
        let text = params.text;
        self.entries.get(key, |entry| {
            let start = entry.word_start as usize;
            let end = start + entry.word_len();
            entry.font_id == params.font_id
                && entry.font_generation == params.font_generation
                && entry.flags() == flags
                && entry.variation_key == variation.0
                && entry.features_key == variation.1
                && word_buf.as_bytes().get(start..end) == Some(text.as_bytes())
        })
    }

    fn insert(
        &mut self,
        key: WordShapeKey,
        params: &ShapeRunParams<'_>,
        glyphs: &[ShapedGlyph],
        advance: f32,
        variation: (u64, u64),
    ) {
        let word = params.text;
        let (Ok(word_len), Ok(glyph_len)) = (u8::try_from(word.len()), u16::try_from(glyphs.len()))
        else {
            return;
        };
        let word_cap = self.max_entries.saturating_mul(16).max(1024);
        let glyph_cap = self.max_entries.saturating_mul(12).max(1024);
        if self.word_buf.len() + word.len() > word_cap
            || self.glyph_buf.len() + self.full_glyphs.len() + glyphs.len() > glyph_cap
        {
            self.entries.clear();
            self.word_buf.clear();
            self.glyph_buf.clear();
            self.full_glyphs.clear();
        }
        let word_start = u32::try_from(self.word_buf.len()).unwrap_or(u32::MAX);
        self.word_buf.push_str(word);
        let offset = params.source_offset;
        let mut start = self.glyph_buf.len();
        grow_steps(&mut self.glyph_buf, glyphs.len(), COMPACT_STEP, glyph_cap);
        let full = params.font_size_px <= 0.0 || !self.push_compact(glyphs, offset);
        if full {
            self.glyph_buf.truncate(start);
            start = self.full_glyphs.len();
            grow_steps(&mut self.full_glyphs, glyphs.len(), FULL_STEP, glyph_cap);
            for glyph in glyphs {
                let mut local = *glyph;
                local.cluster = local.cluster.saturating_sub(offset);
                self.full_glyphs.push(local);
            }
        }
        let glyph_start = u32::try_from(start).unwrap_or(u32::MAX);
        let flags = word_shape_flags(params) | (u8::from(full) << 4);
        let packed = u32::from(word_len) | (u32::from(glyph_len) << 8) | (u32::from(flags) << 24);
        let entry = WordShapeEntry {
            variation_key: variation.0,
            features_key: variation.1,
            word_start,
            glyph_start,
            font_id: params.font_id,
            font_generation: params.font_generation,
            advance,
            packed,
        };
        self.entries.insert(key, entry);
    }

    /// Give back the room that nothing uses. A long page fills the cache several times, and after
    /// the last time most of it is empty.
    fn release_spare(&mut self) {
        if self.glyph_buf.capacity() > self.glyph_buf.len() * 2 {
            self.glyph_buf.shrink_to_fit();
        }
        if self.full_glyphs.capacity() > self.full_glyphs.len() * 2 {
            self.full_glyphs.shrink_to_fit();
        }
        if self.word_buf.capacity() > self.word_buf.len() * 2 {
            self.word_buf.shrink_to_fit();
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.word_buf = String::new();
        self.glyph_buf = Vec::new();
        self.full_glyphs = Vec::new();
    }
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

    /// Replace a caps mode the font has no feature for with the mode the reference falls back to.
    fn resolve_caps_features(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
    ) -> Option<ShapeFeatures> {
        if features.caps == CapsMode::Normal || !has_font_data(params) {
            return None;
        }
        let entry = self.base_font_for(params);
        let font = entry.font.as_ref()?;
        let caps = match features.caps {
            CapsMode::PetiteCaps if !gsub_has_feature(font, *b"pcap") => CapsMode::SmallCaps,
            CapsMode::AllPetiteCaps if !gsub_has_feature(font, *b"pcap") => CapsMode::AllSmallCaps,
            CapsMode::Unicase
                if !gsub_has_feature(font, *b"unic") && gsub_has_feature(font, *b"smcp") =>
            {
                let mut resolved = features.clone();
                resolved.unicase_small_caps = true;
                return Some(resolved);
            }
            caps => caps,
        };
        if caps == features.caps {
            return None;
        }
        let mut resolved = features.clone();
        resolved.caps = caps;
        Some(resolved)
    }

    fn shape_run_plain(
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

    /// Which case categories the font cannot serve with its own caps features.
    fn caps_synthesis_targets_for(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
    ) -> Option<(bool, bool)> {
        if features.caps == CapsMode::Normal || !has_font_data(params) {
            return None;
        }
        let entry = self.base_font_for(params);
        let font = entry.font.as_ref()?;
        let (lower, upper) = caps_synthesis_targets(features.caps);
        let lower_synth = lower.is_some_and(|tag| caps_tag_missing(font, features, tag));
        let upper_synth = upper.is_some_and(|tag| caps_tag_missing(font, features, tag));
        (lower_synth || upper_synth).then_some((lower_synth, upper_synth))
    }

    /// Shape the run in segments when the font lacks the caps feature; false leaves it alone.
    fn shape_synthetic_caps(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) -> bool {
        let mut sink = ShapeCapsSink { out };
        run_caps_segments(self, params, features, 0, &mut sink).is_some()
    }

    /// Measure a synthesized caps run segment by segment; None leaves the normal path.
    fn measure_synthetic_caps(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim_local_offset: usize,
        known_single_word: bool,
        scratch: &mut ShapedBuffer,
    ) -> Option<(f32, f32)> {
        let mut sink = MeasureCapsSink {
            scratch,
            known_single_word,
            total: 0.0,
            trailing: 0.0,
        };
        run_caps_segments(self, params, features, trim_local_offset, &mut sink)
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

    /// Shape one run between `context` text and append only the run's own glyphs to `out`.
    /// A glyph cluster straddling either boundary falls back to shaping the run alone.
    #[inline]
    pub fn shape_run_in_context(
        &mut self,
        params: ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        out: &mut ShapedBuffer,
    ) {
        self.shape_run_in_context_with_features(params, context, &ShapeFeatures::default(), out);
    }

    /// Shape one run between `context` text with extra OpenType features.
    pub fn shape_run_in_context_with_features(
        &mut self,
        params: ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) {
        let resolved = self.resolve_caps_features(&params, features);
        let features = resolved.as_ref().unwrap_or(features);
        if features.caps != CapsMode::Normal && self.shape_synthetic_caps(params, features, out) {
            return;
        }
        if context.is_empty() || params.text.is_empty() || !has_font_data(&params) {
            self.shape_run_plain(params, features, out);
            return;
        }
        let joined = self.join_context(params.text, context);
        self.shape_joined(params, context, &joined, features, out);
        self.context_text = joined;
    }

    fn join_context(&mut self, text: &str, context: ShapeContext<'_>) -> String {
        self.context_runs = self.context_runs.saturating_add(1);
        let mut joined = std::mem::take(&mut self.context_text);
        joined.clear();
        joined.push_str(context.before);
        joined.push_str(text);
        joined.push_str(context.after);
        joined
    }

    fn context_cache_entry(
        &mut self,
        joined: &ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        features: &ShapeFeatures,
    ) -> Option<(WordShapeKey, (u64, u64))> {
        let (key, variation) = self.cache_entry_params(joined, features, false)?;
        let tag = context_key(context);
        Some((
            (key ^ tag).wrapping_mul(WORD_KEY_MIX),
            (variation.0 ^ tag, variation.1),
        ))
    }

    fn shape_joined(
        &mut self,
        params: ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        joined: &str,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) {
        let Ok(glyph_start) = u32::try_from(out.glyphs.len()) else {
            return;
        };
        let joined_params = ShapeRunParams {
            text: joined,
            ..params
        };
        let cache_entry = self.context_cache_entry(&joined_params, context, features);
        let cached = cache_entry
            .and_then(|(key, variation)| self.cache.lookup(key, &joined_params, variation));
        let advance = if let Some(entry) = cached {
            self.cache.hits = self.cache.hits.saturating_add(1);
            self.cache.append_cached(entry, out, params)
        } else {
            let unit_advance = self.shape_unit_glyphs_in_context(
                &joined_params,
                context.before.len(),
                &params,
                features,
                out,
            );
            if let Some((key, variation)) = cache_entry {
                self.cache.misses = self.cache.misses.saturating_add(1);
                let added = out.glyphs.get(glyph_start as usize..).unwrap_or(&[]);
                self.cache
                    .insert(key, &joined_params, added, unit_advance, variation);
            }
            scale_glyphs(&mut out.glyphs[glyph_start as usize..], params)
        };
        out.runs.push(build_run(params, glyph_start, advance, out));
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

    /// Measure through the word cache, filling it on a miss: the layout pass that follows
    /// a measurement needs the same glyphs, so the run is shaped only once.
    fn measure_joined(
        &mut self,
        params: ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        joined: &str,
        trim: usize,
        features: &ShapeFeatures,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        let scale = params.font_size_px;
        let joined_params = ShapeRunParams {
            text: joined,
            ..params
        };
        let cache_entry = self.context_cache_entry(&joined_params, context, features);
        if let Some((key, variation)) = cache_entry {
            if let Some(entry) = self.cache.lookup(key, &joined_params, variation) {
                self.cache.hits = self.cache.hits.saturating_add(1);
                let unit_trailing = if trim >= params.text.len() {
                    0.0
                } else {
                    self.cache.trailing_advance(entry, trim, params.is_vertical)
                };
                return (entry.advance * scale, unit_trailing * scale);
            }
        }
        let mark = scratch.glyphs.len();
        let run_mark = scratch.runs.len();
        self.shape_joined(params, context, joined, features, scratch);
        let advance = scratch.runs.get(run_mark).map_or(0.0, |run| run.advance);
        let trailing = trailing_unit_advance(
            &scratch.glyphs[mark..],
            params.source_offset,
            trim,
            params.text.len(),
            params.is_vertical,
        );
        scratch.glyphs.truncate(mark);
        scratch.runs.truncate(run_mark);
        (advance, trailing)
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

    fn measure_uncached_advance(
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

    #[inline]
    fn cache_entry_params(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
        known_single_word: bool,
    ) -> Option<(WordShapeKey, (u64, u64))> {
        let text = params.text;
        if self.cache.max_entries == 0
            || text.is_empty()
            || text.len() > CACHEABLE_WORD_MAX_BYTES
            || params.letter_spacing != 0.0
            || params.word_spacing != 0.0
        {
            return None;
        }
        if !known_single_word {
            let body = text.strip_suffix(' ').unwrap_or(text);
            if contains_whitespace(body) {
                return None;
            }
        }
        let variation = self.variation_key(params);
        let features = features_key(features);
        let combined = variation.wrapping_mul(WORD_KEY_MIX) ^ features;
        Some((
            word_shape_key(params, text, combined),
            (variation, features),
        ))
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

    fn shape_unit_glyphs(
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
    fn glyph_count_exceeds_limit(input_len: usize, glyph_count: usize) -> bool {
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

    #[inline]
    fn ascii_eligible(params: &ShapeRunParams<'_>, features: &ShapeFeatures) -> bool {
        if params.is_rtl
            || params.is_vertical
            || !params.options.kerning
            || !features_are_default(features)
            || !has_font_data(params)
        {
            return false;
        }
        ascii_printable(params.text.as_bytes())
    }

    #[inline]
    fn ascii_slot_for(&mut self, key: AsciiKey) -> Option<usize> {
        if let Some(slot) = self.ascii_tables.get(self.ascii_last_slot) {
            if slot.key == key {
                return Some(self.ascii_last_slot);
            }
        }
        let index = self.ascii_tables.iter().position(|slot| slot.key == key)?;
        self.ascii_last_slot = index;
        Some(index)
    }

    fn ascii_table_slot(
        &mut self,
        params: &ShapeRunParams<'_>,
        font_key: FontKey,
    ) -> Option<usize> {
        let key = AsciiKey {
            font_id: params.font_id,
            font_generation: params.font_generation,
            face_index: params.face_index,
            variation: font_key.3,
        };
        if let Some(slot) = self.ascii_slot_for(key) {
            return Some(slot);
        }
        let data = if params.font_bytes.is_empty() {
            params.font_blob.map_or(&[][..], |blob| blob.data())
        } else {
            params.font_bytes
        };
        let table = self
            .font_cache
            .get(&font_key)
            .and_then(|font| AsciiTable::build(font, data, params.face_index));
        let slot = AsciiSlot { key, table };
        let index = if self.ascii_tables.len() >= ASCII_TABLE_CACHE_MAX {
            let victim = (self.ascii_last_slot + 1) % self.ascii_tables.len();
            self.ascii_tables[victim] = slot;
            victim
        } else {
            let index = self.ascii_tables.len();
            self.ascii_tables.push(slot);
            index
        };
        self.ascii_last_slot = index;
        Some(index)
    }

    #[inline]
    fn ascii_prepare(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
    ) -> Option<(usize, u16)> {
        #[cfg(test)]
        if self.ascii_disabled {
            return None;
        }
        if !Self::ascii_eligible(params, features) {
            return None;
        }
        if let Some(hot) = self.ascii_last {
            if hot.matches(params)
                && self
                    .ascii_tables
                    .get(hot.slot)
                    .is_some_and(|slot| slot.key == hot.key)
            {
                return Some((hot.slot, hot.units));
            }
        }
        #[cfg(test)]
        {
            self.ascii_slow_lookups = self.ascii_slow_lookups.saturating_add(1);
        }
        let (font_key, units_per_em) = self.font_instance(params)?;
        if units_per_em == 0 {
            return None;
        }
        let slot = self.ascii_table_slot(params, font_key)?;
        self.ascii_last = Some(AsciiHot {
            font_id: params.font_id,
            font_generation: params.font_generation,
            face_index: params.face_index,
            weight_bits: params.options.weight.to_bits(),
            size_bits: params.font_size_px.to_bits(),
            optical_size: params.options.optical_size,
            key: AsciiKey {
                font_id: params.font_id,
                font_generation: params.font_generation,
                face_index: params.face_index,
                variation: font_key.3,
            },
            units: units_per_em,
            slot,
        });
        Some((slot, units_per_em))
    }

    /// Shape a pure ASCII horizontal run, scaled and spaced unless unit_only.
    fn shape_ascii_run(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
        unit_only: bool,
    ) -> Option<f32> {
        let (slot, units_per_em) = self.ascii_prepare(&params, features)?;
        let key = self.ascii_tables.get(slot)?.key;
        let font_key: FontKey = (
            key.font_id,
            key.font_generation,
            key.face_index,
            key.variation,
        );
        let bytes = params.text.as_bytes();
        let unit_scale = 1.0 / f32::from(units_per_em);
        let scale = if unit_only { 1.0 } else { params.font_size_px };
        let source_offset = params.source_offset;
        let spacing_active =
            !unit_only && (params.letter_spacing != 0.0 || params.word_spacing != 0.0);
        let y_advance = 0.0_f32 * scale;
        let x_offset = 0.0_f32 * scale;
        let y_offset = -0.0_f32 * scale;
        let mark = out.glyphs.len();
        reserve_glyphs(&mut out.glyphs, bytes.len());
        let Self {
            ascii_tables,
            font_cache,
            buffer,
            plan_cache,
            ascii_hits,
            ..
        } = self;
        let table = ascii_tables.get_mut(slot)?.table.as_mut()?;
        let mut advance = 0.0;
        let mut last_cluster: Option<u32> = None;
        let scanned = table.scan_ascii(
            bytes,
            |table, index| {
                let font = font_cache.get(&font_key)?;
                ascii_pair_value(
                    font, buffer, plan_cache, &params, features, font_key.3, table, index,
                )
            },
            |table, byte, index, units, prev_pair| {
                let flags = u8::from(prev_pair != 0) * FLAG_UNSAFE_TO_BREAK;
                let cluster =
                    source_offset.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
                let unit_advance = units as f32 * unit_scale;
                let mut x_advance = unit_advance * scale;
                if spacing_active {
                    let is_new_cluster = last_cluster != Some(cluster);
                    if is_new_cluster {
                        last_cluster = Some(cluster);
                        let mut spacing = params.letter_spacing;
                        if byte == b' ' {
                            spacing += params.word_spacing;
                        }
                        x_advance += spacing;
                    }
                }
                advance += x_advance;
                out.glyphs.push(ShapedGlyph {
                    glyph_id: u32::from(table.glyph(byte)),
                    cluster,
                    x_advance,
                    y_advance,
                    x_offset,
                    y_offset,
                    flags,
                });
            },
        );
        if scanned.is_none() {
            out.glyphs.truncate(mark);
            return None;
        }
        *ascii_hits = ascii_hits.saturating_add(1);
        Some(advance)
    }

    /// Measure a pure ASCII horizontal run without touching the word caches.
    fn measure_ascii_direct(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim_local_offset: usize,
        known_single_word: bool,
    ) -> Option<(f32, f32)> {
        let (slot, units_per_em) = self.ascii_prepare(params, features)?;
        let key = self.ascii_tables.get(slot)?.key;
        let font_key: FontKey = (
            key.font_id,
            key.font_generation,
            key.face_index,
            key.variation,
        );
        let unit_scale = 1.0 / f32::from(units_per_em);
        let cacheable = self.cache.max_entries != 0
            && params.text.len() <= CACHEABLE_WORD_MAX_BYTES
            && (known_single_word || {
                let body = params.text.strip_suffix(' ').unwrap_or(params.text);
                !contains_whitespace(body)
            });
        let spacing_active = params.letter_spacing != 0.0 || params.word_spacing != 0.0;
        let scaled_per_glyph = !cacheable || spacing_active;
        let Self {
            ascii_tables,
            font_cache,
            buffer,
            plan_cache,
            ascii_hits,
            ..
        } = self;
        let table = ascii_tables.get_mut(slot)?.table.as_mut()?;
        let measured = table.measure_ascii(
            params.text.as_bytes(),
            params.source_offset,
            trim_local_offset,
            unit_scale,
            params.font_size_px,
            scaled_per_glyph,
            params.letter_spacing,
            params.word_spacing,
            |table, index| {
                let font = font_cache.get(&font_key)?;
                ascii_pair_value(
                    font, buffer, plan_cache, params, features, font_key.3, table, index,
                )
            },
        )?;
        *ascii_hits = ascii_hits.saturating_add(1);
        Some(measured)
    }

    /// Shape `joined` and keep the unit glyphs of the `params.text` slice at `before_len`.
    /// Clusters are rebased onto `params.source_offset`; returns the kept unit advance.
    fn shape_unit_glyphs_in_context(
        &mut self,
        joined: &ShapeRunParams<'_>,
        before_len: usize,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) -> f32 {
        let mark = out.glyphs.len();
        let local = ShapeRunParams {
            source_offset: 0,
            ..*joined
        };
        self.shape_unit_glyphs(&local, features, out);
        let start = u32::try_from(before_len).unwrap_or(u32::MAX);
        let end = start.saturating_add(u32::try_from(params.text.len()).unwrap_or(u32::MAX));
        let joined_end = u32::try_from(joined.text.len()).unwrap_or(u32::MAX);
        let has_cluster = |offset: u32| out.glyphs[mark..].iter().any(|g| g.cluster == offset);
        let clean_start = start == 0 || has_cluster(start);
        let clean_end = end >= joined_end || has_cluster(end);
        if !clean_start || !clean_end {
            out.glyphs.truncate(mark);
            return self.shape_unit_glyphs(params, features, out);
        }
        let mut advance = 0.0;
        let mut write = mark;
        for read in mark..out.glyphs.len() {
            let glyph = out.glyphs[read];
            if glyph.cluster < start || glyph.cluster >= end {
                continue;
            }
            advance += primary_advance(&glyph, params.is_vertical);
            out.glyphs[write] = ShapedGlyph {
                cluster: params.source_offset.saturating_add(glyph.cluster - start),
                ..glyph
            };
            write += 1;
        }
        out.glyphs.truncate(write);
        advance
    }
}

/// Shape one ASCII pair to learn its kerning delta and reject non-pair positioning.
#[expect(
    clippy::too_many_arguments,
    reason = "pair shaping needs run, cache and table state"
)]
fn ascii_pair_value(
    font: &Font,
    buffer: &mut Buffer,
    plan_cache: &mut FxHashMap<PlanKey, ShapePlan>,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    variation: u64,
    table: &AsciiTable,
    index: usize,
) -> Option<i16> {
    let bytes = params.text.as_bytes();
    let first = *bytes.get(index)?;
    let second = *bytes.get(index + 1)?;
    let pair_text = params.text.get(index..index + 2)?;
    let pair_params = ShapeRunParams {
        text: pair_text,
        source_offset: 0,
        ..*params
    };
    if !shape_with_cached_plan(font, buffer, plan_cache, &pair_params, features, variation) {
        return None;
    }
    let infos = buffer.glyph_infos();
    let positions = buffer.glyph_positions();
    if infos.len() != 2 || positions.len() != 2 {
        return Some(PAIR_SLOW);
    }
    let (info0, info1) = (infos.first()?, infos.get(1)?);
    let (pos0, pos1) = (positions.first()?, positions.get(1)?);
    if info0.glyph_id != u32::from(table.glyph(first))
        || info1.glyph_id != u32::from(table.glyph(second))
        || info0.cluster != 0
        || info1.cluster != 1
    {
        return Some(PAIR_SLOW);
    }
    if pos0.x_offset != 0
        || pos0.y_offset != 0
        || pos1.x_offset != 0
        || pos1.y_offset != 0
        || pos0.y_advance != 0
        || pos1.y_advance != 0
    {
        return Some(PAIR_SLOW);
    }
    let delta = pos0.x_advance - table.advance(first);
    if pos1.x_advance != table.advance(second) {
        return Some(PAIR_SLOW);
    }
    let Ok(delta) = i16::try_from(delta) else {
        return Some(PAIR_SLOW);
    };
    if delta == PAIR_NEW || delta == PAIR_SLOW {
        return Some(PAIR_SLOW);
    }
    let kerned = delta != 0;
    if info0.flags().is_unsafe_to_break() || info1.flags().is_unsafe_to_break() != kerned {
        return Some(PAIR_SLOW);
    }
    Some(delta)
}

/// Keeps a context-shaped word cache entry apart from the same text shaped alone or split
/// elsewhere: the joined text plus both context lengths determine the kept glyphs.
fn context_key(context: ShapeContext<'_>) -> u64 {
    let before = u64::from(u32::try_from(context.before.len()).unwrap_or(u32::MAX));
    let after = u64::from(u32::try_from(context.after.len()).unwrap_or(u32::MAX));
    (((before << 32) | after) ^ CONTEXT_KEY_TAG).wrapping_mul(WORD_KEY_MIX)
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

/// The lowercase and uppercase caps tags a mode wants, when it has one for each case.
fn caps_synthesis_targets(caps: CapsMode) -> (Option<[u8; 4]>, Option<[u8; 4]>) {
    match caps {
        CapsMode::Normal | CapsMode::TitlingCaps => (None, None),
        CapsMode::SmallCaps => (Some(*b"smcp"), None),
        CapsMode::AllSmallCaps => (Some(*b"smcp"), Some(*b"c2sc")),
        CapsMode::PetiteCaps => (Some(*b"pcap"), None),
        CapsMode::AllPetiteCaps => (Some(*b"pcap"), Some(*b"c2pc")),
        CapsMode::Unicase => (None, Some(*b"unic")),
    }
}

/// A tag is missing when the font has no such GSUB feature and the style did not turn it off.
fn caps_tag_missing(font: &Font, features: &ShapeFeatures, tag: [u8; 4]) -> bool {
    let disabled = features
        .extra_features
        .iter()
        .rev()
        .find(|(existing, _)| *existing == tag)
        .is_some_and(|(_, value)| *value == 0);
    !disabled && !gsub_has_feature(font, tag)
}

fn gsub_has_feature(font: &Font, tag: [u8; 4]) -> bool {
    let Some(data) = font.tables().gsub_data() else {
        return false;
    };
    let be_u16 = |at: usize| {
        let pair = data.get(at..at + 2)?;
        Some(usize::from(u16::from_be_bytes([pair[0], pair[1]])))
    };
    let Some(offset) = be_u16(6) else {
        return false;
    };
    let Some(count) = be_u16(offset) else {
        return false;
    };
    let record_start = offset + 2;
    (0..count).any(|index| {
        let record = record_start + index * 6;
        data.get(record..record + 4) == Some(&tag[..])
    })
}

struct CapsSegment {
    start: usize,
    end: usize,
    synth: bool,
}

fn caps_segments(text: &str, lower_synth: bool, upper_synth: bool) -> Vec<CapsSegment> {
    let boundaries = grapheme_boundaries(text);
    let mut segments: Vec<CapsSegment> = Vec::new();
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0] as usize, pair[1] as usize);
        let synth = text[start..end].chars().any(|ch| {
            if ch.is_lowercase() {
                lower_synth
            } else if ch.is_uppercase() {
                upper_synth
            } else {
                false
            }
        });
        match segments.last_mut() {
            Some(last) if last.synth == synth => last.end = end,
            _ => segments.push(CapsSegment { start, end, synth }),
        }
    }
    segments
}

/// `text` mapped to one case, recording where each source byte starts in the result.
fn case_map<I: Iterator<Item = char>>(
    text: &str,
    mut map_char: impl FnMut(char) -> I,
) -> (String, Vec<(u32, u32)>) {
    let mut mapped = String::with_capacity(text.len());
    let mut map: Vec<(u32, u32)> = Vec::with_capacity(text.len() + 1);
    for (original, ch) in text.char_indices() {
        map.push((mapped.len() as u32, original as u32));
        for next in map_char(ch) {
            mapped.push(next);
        }
    }
    map.push((mapped.len() as u32, text.len() as u32));
    (mapped, map)
}

fn map_original_to_transformed(map: &[(u32, u32)], original: usize, fallback: usize) -> usize {
    let target = u32::try_from(original).unwrap_or(u32::MAX);
    map.iter()
        .find(|(_, source)| *source >= target)
        .map_or(fallback, |(mapped, _)| *mapped as usize)
}

/// Rebase glyph clusters shaped on a transformed segment back onto the source segment.
fn remap_synthetic_clusters(glyphs: &mut [ShapedGlyph], source_offset: u32, map: &[(u32, u32)]) {
    for glyph in glyphs {
        let local = glyph.cluster.saturating_sub(source_offset);
        let index = map.partition_point(|(mapped, _)| *mapped <= local);
        if index > 0 {
            glyph.cluster = source_offset.saturating_add(map[index - 1].1);
        }
    }
}

/// Sink for the shared caps synthesis segment walk.
trait CapsSegmentSink {
    type Output;

    fn synth(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        map: &[(u32, u32)],
        trim: usize,
    );

    fn plain(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim: usize,
    );

    fn finish(&mut self) -> Self::Output;
}

struct ShapeCapsSink<'a> {
    out: &'a mut ShapedBuffer,
}

impl CapsSegmentSink for ShapeCapsSink<'_> {
    type Output = ();

    fn synth(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        map: &[(u32, u32)],
        _trim: usize,
    ) {
        let glyph_mark = self.out.glyphs.len();
        shaper.shape_run_plain(params, features, &mut *self.out);
        remap_synthetic_clusters(
            &mut self.out.glyphs[glyph_mark..],
            params.source_offset,
            map,
        );
    }

    fn plain(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        _trim: usize,
    ) {
        shaper.shape_run_plain(params, features, &mut *self.out);
    }

    fn finish(&mut self) {}
}

struct MeasureCapsSink<'a> {
    scratch: &'a mut ShapedBuffer,
    known_single_word: bool,
    total: f32,
    trailing: f32,
}

impl MeasureCapsSink<'_> {
    fn measure(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim: usize,
    ) -> (f32, f32) {
        shaper.measure_plain(
            params,
            features,
            trim,
            self.known_single_word,
            &mut *self.scratch,
        )
    }
}

impl CapsSegmentSink for MeasureCapsSink<'_> {
    type Output = (f32, f32);

    fn synth(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        map: &[(u32, u32)],
        trim: usize,
    ) {
        let mapped_trim = map_original_to_transformed(map, trim, params.text.len());
        let (total, trailing) = self.measure(shaper, params, features, mapped_trim);
        self.total += total;
        self.trailing += trailing;
    }

    fn plain(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim: usize,
    ) {
        let (total, trailing) = self.measure(shaper, params, features, trim);
        self.total += total;
        self.trailing += trailing;
    }

    fn finish(&mut self) -> (f32, f32) {
        (self.total, self.trailing)
    }
}

/// Features for one caps segment: the caps mode it shapes under and whether it is synthesized.
fn caps_segment_features(
    features: &ShapeFeatures,
    caps: CapsMode,
    synthetic: bool,
) -> ShapeFeatures {
    let mut out = features.clone();
    out.caps = caps;
    out.unicase_small_caps = false;
    out.synthetic_caps = synthetic;
    out
}

fn run_caps_segments<S: CapsSegmentSink>(
    shaper: &mut Shaper,
    params: ShapeRunParams<'_>,
    features: &ShapeFeatures,
    trim_local_offset: usize,
    sink: &mut S,
) -> Option<S::Output> {
    let (lower_synth, upper_synth) = shaper.caps_synthesis_targets_for(&params, features)?;
    let segments = caps_segments(params.text, lower_synth, upper_synth);
    if !segments.iter().any(|segment| segment.synth) {
        return None;
    }
    let text = params.text;
    for segment in segments {
        let segment_text = &text[segment.start..segment.end];
        let segment_len = segment.end - segment.start;
        let trim = trim_local_offset
            .saturating_sub(segment.start)
            .min(segment_len);
        let segment_offset = params
            .source_offset
            .saturating_add(u32::try_from(segment.start).unwrap_or(u32::MAX));
        if segment.synth {
            let (mapped, map, scale, caps) = if features.unicase_small_caps {
                let (lower, map) = case_map(segment_text, char::to_lowercase);
                (lower, map, 1.0, CapsMode::SmallCaps)
            } else {
                let (upper, map) = case_map(segment_text, char::to_uppercase);
                (upper, map, SYNTHETIC_CAPS_SCALE, CapsMode::Normal)
            };
            let segment_params = ShapeRunParams {
                text: &mapped,
                source_offset: segment_offset,
                font_size_px: params.font_size_px * scale,
                ..params
            };
            let segment_features = caps_segment_features(features, caps, true);
            sink.synth(shaper, segment_params, &segment_features, &map, trim);
            continue;
        }
        let segment_params = ShapeRunParams {
            text: segment_text,
            source_offset: segment_offset,
            ..params
        };
        if features.unicase_small_caps {
            let segment_features = caps_segment_features(features, CapsMode::Normal, false);
            sink.plain(shaper, segment_params, &segment_features, trim);
        } else {
            sink.plain(shaper, segment_params, features, trim);
        }
    }
    Some(sink.finish())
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

fn hash_word(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut hash = 0u64;
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        hash = (hash.rotate_left(5) ^ word).wrapping_mul(WORD_KEY_MIX);
    }
    if !remainder.is_empty() {
        let mut tail = [0u8; 8];
        tail[..remainder.len()].copy_from_slice(remainder);
        let word = u64::from_le_bytes(tail);
        hash = (hash.rotate_left(5) ^ word).wrapping_mul(WORD_KEY_MIX);
    }
    hash
}

#[inline]
fn word_shape_key(params: &ShapeRunParams<'_>, text: &str, variation: u64) -> WordShapeKey {
    let mut hash = hash_word(text);
    hash = (hash.rotate_left(5) ^ u64::from(params.font_id)).wrapping_mul(WORD_KEY_MIX);
    hash = (hash.rotate_left(5) ^ u64::from(params.font_generation)).wrapping_mul(WORD_KEY_MIX);
    let flags = word_shape_flags(params);
    hash = (hash.rotate_left(5) ^ u64::from(flags)).wrapping_mul(WORD_KEY_MIX);
    hash = (hash.rotate_left(5) ^ variation).wrapping_mul(WORD_KEY_MIX);
    hash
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
fn build_unit_glyph(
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
fn is_word_space(ch: Option<char>) -> bool {
    matches!(ch, Some(' ' | '\u{00a0}'))
}
fn is_spacing_skippable(ch: char) -> bool {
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
fn scale_glyphs(glyphs: &mut [ShapedGlyph], params: ShapeRunParams<'_>) -> f32 {
    let ascii = params.text.is_ascii();
    let grapheme_starts = if params.letter_spacing != 0.0 && !ascii {
        Some(grapheme_boundaries(params.text))
    } else {
        None
    };
    let bytes = params.text.as_bytes();
    let mut advance = 0.0;
    let mut last_cluster: Option<u32> = None;
    for glyph in glyphs {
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
        let mut spacing = 0.0;
        if is_new_cluster && is_grapheme_start && ch.is_none_or(|c| !is_spacing_skippable(c)) {
            spacing = params.letter_spacing;
            if is_word_space(ch) {
                spacing += params.word_spacing;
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
fn primary_advance(glyph: &ShapedGlyph, is_vertical: bool) -> f32 {
    if is_vertical {
        glyph.y_advance
    } else {
        glyph.x_advance
    }
}
fn build_run(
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
fn measure_fallback_advance(params: &ShapeRunParams<'_>, trim_local_offset: usize) -> (f32, f32) {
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

fn shape_fallback_units(params: &ShapeRunParams<'_>, out: &mut ShapedBuffer) -> f32 {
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

#[cfg(test)]
mod tests;
