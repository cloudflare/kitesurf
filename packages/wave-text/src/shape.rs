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
const ADVANCE_CACHE_MAX_ENTRIES: usize = 32_768;
const ADVANCE_CACHE_WORD_BUF_MAX_BYTES: usize = 512 * 1024;
const PAIR_CACHE_MAX_ENTRIES: usize = 2048;
const FLAG_UNSAFE_TO_BREAK: u8 = 0x01;
const FALLBACK_ADVANCE_RATIO: f32 = 0.6;
const FALLBACK_WIDE_RATIO: f32 = 1.0;
const FALLBACK_HALF_RATIO: f32 = 0.5;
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

    /// Return the source byte range covered by a glyph slice, end exclusive.
    pub fn source_range_for_glyph_slice(
        &self,
        glyph_start: u32,
        glyph_len: u32,
    ) -> Option<(u32, u32)> {
        if glyph_len == 0 {
            return None;
        }
        let start = glyph_start as usize;
        let end = start.checked_add(glyph_len as usize)?;
        let slice = self.glyphs.get(start..end)?;
        let min_cluster = slice.iter().map(|glyph| glyph.cluster).min()?;
        let max_cluster = slice.iter().map(|glyph| glyph.cluster).max()?;
        let mut source_end = None;
        for run in &self.runs {
            let run_start = run.glyph_start as usize;
            let Some(run_end) = run_start.checked_add(run.glyph_len as usize) else {
                continue;
            };
            if run_end <= start || run_start >= end {
                continue;
            }
            if run_start == start && run_end == end {
                return Some((run.source_start, run.source_end));
            }
            source_end = Some(source_end.unwrap_or(0).max(run.source_end));
        }
        let next = self
            .glyphs
            .iter()
            .map(|g| g.cluster)
            .filter(|&c| c > max_cluster)
            .min();
        let end_offset = next.zip(source_end).map_or_else(
            || next.or(source_end).unwrap_or(max_cluster),
            |(next, run_end)| next.min(run_end),
        );
        Some((min_cluster, end_offset))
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

/// One per-face ASCII table slot, keyed by font identity and variation.
struct AsciiSlot {
    key: AsciiKey,
    table: Option<AsciiTable>,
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

#[derive(Clone, Copy, Debug)]
struct WordShapeEntry {
    variation_key: u64,
    word_start: u32,
    glyph_start: u32,
    font_id: u32,
    font_generation: u32,
    advance: f32,
    /// Word length in bits 0..8, glyph length in bits 8..24, flags in bits 24..32.
    packed: u32,
}
const _: () = assert!(size_of::<WordShapeEntry>() <= 32);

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
    if glyphs.len() < QUARTER_FROM {
        glyphs.reserve(extra);
        return;
    }
    let target = glyphs.len().saturating_add(extra.max(glyphs.len() / 4));
    if target > glyphs.capacity() {
        glyphs.reserve_exact(target - glyphs.len());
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
        variation: u64,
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
                && entry.variation_key == variation
                && word_buf.as_bytes().get(start..end) == Some(text.as_bytes())
        })
    }

    fn insert(
        &mut self,
        key: WordShapeKey,
        params: &ShapeRunParams<'_>,
        glyphs: &[ShapedGlyph],
        advance: f32,
        variation: u64,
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
            variation_key: variation,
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

#[derive(Clone, Copy, Debug)]
struct WordAdvanceEntry {
    variation_key: u64,
    word_start: u32,
    font_id: u32,
    font_generation: u32,
    unit_advance: f32,
    unit_trailing: f32,
    /// Word length in bits 0..8, flags in bits 8..16, trim length in bits 16..32.
    packed: u32,
}
const _: () = assert!(size_of::<WordAdvanceEntry>() <= 32);

impl WordAdvanceEntry {
    #[inline]
    fn word_len(self) -> usize {
        (self.packed & 0xff) as usize
    }

    #[inline]
    fn flags(self) -> u8 {
        ((self.packed >> 8) & 0xff) as u8
    }

    #[inline]
    fn trim_len(self) -> usize {
        (self.packed >> 16) as usize
    }
}

#[derive(Debug)]
struct WordAdvanceCache {
    entries: SetAssocCache<WordAdvanceEntry>,
    word_buf: String,
    hits: u64,
    misses: u64,
}

impl WordAdvanceCache {
    fn new() -> Self {
        Self {
            entries: SetAssocCache::new(ADVANCE_CACHE_MAX_ENTRIES),
            word_buf: String::new(),
            hits: 0,
            misses: 0,
        }
    }

    #[inline]
    fn lookup(
        &mut self,
        key: WordShapeKey,
        params: &ShapeRunParams<'_>,
        trim_local_offset: usize,
        variation: u64,
    ) -> Option<(f32, f32)> {
        let flags = word_shape_flags(params);
        let word_buf = &self.word_buf;
        let text = params.text;
        let entry = self.entries.get(key, |entry| {
            let start = entry.word_start as usize;
            let end = start + entry.word_len();
            entry.font_id == params.font_id
                && entry.font_generation == params.font_generation
                && entry.flags() == flags
                && entry.variation_key == variation
                && word_buf.as_bytes().get(start..end) == Some(text.as_bytes())
        })?;
        if trim_local_offset >= params.text.len() {
            return Some((entry.unit_advance, 0.0));
        }
        if trim_local_offset == entry.trim_len() {
            return Some((entry.unit_advance, entry.unit_trailing));
        }
        None
    }

    fn insert(
        &mut self,
        key: WordShapeKey,
        params: &ShapeRunParams<'_>,
        trim_local_offset: usize,
        unit_advance: f32,
        unit_trailing: f32,
        variation: u64,
    ) {
        let word = params.text;
        let Ok(word_len) = u8::try_from(word.len()) else {
            return;
        };
        let trim_len = u16::try_from(trim_local_offset).unwrap_or(u16::MAX);
        if self.word_buf.len() + word.len() > ADVANCE_CACHE_WORD_BUF_MAX_BYTES {
            self.clear();
        }
        let word_start = u32::try_from(self.word_buf.len()).unwrap_or(u32::MAX);
        self.word_buf.push_str(word);
        let flags = word_shape_flags(params);
        let packed = u32::from(word_len) | (u32::from(flags) << 8) | (u32::from(trim_len) << 16);
        let entry = WordAdvanceEntry {
            variation_key: variation,
            word_start,
            font_id: params.font_id,
            font_generation: params.font_generation,
            unit_advance,
            unit_trailing,
            packed,
        };
        self.entries.insert(key, entry);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.word_buf = String::new();
    }

    /// Give back the room that nothing uses, keeping the cached entries.
    fn release_spare(&mut self) {
        if self.word_buf.capacity() > self.word_buf.len() * 2 {
            self.word_buf.shrink_to_fit();
        }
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
    advance_cache: WordAdvanceCache,
    buffer: Buffer,
    base_font_cache: FxHashMap<(u32, u32, u32), BaseFontEntry>,
    /// Variation axes of the last base font asked for, with the key they belong to.
    base_axes: Option<((u32, u32, u32), bool, bool, bool)>,
    font_cache: FxHashMap<FontKey, Font>,
    last_font: Option<(FontKey, u16)>,
    plan_cache: FxHashMap<PlanKey, ShapePlan>,
    pair_cache: FxHashMap<PairKey, bool>,
    ascii_tables: Vec<AsciiSlot>,
    ascii_last_slot: usize,
    #[cfg(test)]
    ascii_disabled: bool,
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
            advance_cache: WordAdvanceCache::new(),
            buffer: Buffer::new(),
            base_font_cache: FxHashMap::default(),
            base_axes: None,
            font_cache: FxHashMap::default(),
            last_font: None,
            plan_cache: FxHashMap::default(),
            pair_cache: FxHashMap::default(),
            ascii_tables: Vec::new(),
            ascii_last_slot: 0,
            #[cfg(test)]
            ascii_disabled: false,
            ascii_hits: 0,
            context_text: String::new(),
            context_runs: 0,
        }
    }

    /// Give back the memory that the caches and shaping buffer do not use. Call it after a layout.
    pub fn release_spare(&mut self) {
        self.cache.release_spare();
        self.advance_cache.release_spare();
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
        let Ok(glyph_start) = u32::try_from(out.glyphs.len()) else {
            return;
        };
        if let Some(advance) = self.shape_ascii_run(params, features, out, false) {
            out.runs.push(build_run(params, glyph_start, advance, out));
            return;
        }
        let cache_entry = self.cache_entry_params(&params, features, false);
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
        let Some((lower_synth, upper_synth)) = self.caps_synthesis_targets_for(&params, features)
        else {
            return false;
        };
        let segments = caps_segments(params.text, lower_synth, upper_synth);
        if !segments.iter().any(|segment| segment.synth) {
            return false;
        }
        let text = params.text;
        for segment in segments {
            let segment_text = &text[segment.start..segment.end];
            let segment_offset = params
                .source_offset
                .saturating_add(u32::try_from(segment.start).unwrap_or(u32::MAX));
            if segment.synth {
                let (mapped, map, scale, caps) = if features.unicase_small_caps {
                    let (lower, map) = lowercase_with_map(segment_text);
                    (lower, map, 1.0, CapsMode::SmallCaps)
                } else {
                    let (upper, map) = uppercase_with_map(segment_text);
                    (upper, map, SYNTHETIC_CAPS_SCALE, CapsMode::Normal)
                };
                let mut segment_features = features.clone();
                segment_features.caps = caps;
                segment_features.unicase_small_caps = false;
                segment_features.synthetic_caps = true;
                let segment_params = ShapeRunParams {
                    text: &mapped,
                    source_offset: segment_offset,
                    font_size_px: params.font_size_px * scale,
                    ..params
                };
                let glyph_mark = out.glyphs.len();
                self.shape_run_plain(segment_params, &segment_features, out);
                remap_synthetic_clusters(&mut out.glyphs[glyph_mark..], segment_offset, &map);
            } else {
                let segment_params = ShapeRunParams {
                    text: segment_text,
                    source_offset: segment_offset,
                    ..params
                };
                if features.unicase_small_caps {
                    let mut segment_features = features.clone();
                    segment_features.caps = CapsMode::Normal;
                    segment_features.unicase_small_caps = false;
                    self.shape_run_plain(segment_params, &segment_features, out);
                } else {
                    self.shape_run_plain(segment_params, features, out);
                }
            }
        }
        true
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
        let (lower_synth, upper_synth) = self.caps_synthesis_targets_for(&params, features)?;
        let segments = caps_segments(params.text, lower_synth, upper_synth);
        if !segments.iter().any(|segment| segment.synth) {
            return None;
        }
        let text = params.text;
        let mut total = 0.0;
        let mut trailing = 0.0;
        for segment in segments {
            let segment_len = segment.end - segment.start;
            let trim = trim_local_offset
                .saturating_sub(segment.start)
                .min(segment_len);
            let segment_offset = params
                .source_offset
                .saturating_add(u32::try_from(segment.start).unwrap_or(u32::MAX));
            let (segment_total, segment_trailing) = if segment.synth {
                let (mapped, map, scale, caps) = if features.unicase_small_caps {
                    let (lower, map) = lowercase_with_map(&text[segment.start..segment.end]);
                    (lower, map, 1.0, CapsMode::SmallCaps)
                } else {
                    let (upper, map) = uppercase_with_map(&text[segment.start..segment.end]);
                    (upper, map, SYNTHETIC_CAPS_SCALE, CapsMode::Normal)
                };
                let mapped_trim = map_original_to_transformed(&map, trim, mapped.len());
                let mut segment_features = features.clone();
                segment_features.caps = caps;
                segment_features.unicase_small_caps = false;
                segment_features.synthetic_caps = true;
                let segment_params = ShapeRunParams {
                    text: &mapped,
                    source_offset: segment_offset,
                    font_size_px: params.font_size_px * scale,
                    ..params
                };
                self.measure_run_advance_split_plain(
                    segment_params,
                    &segment_features,
                    mapped_trim,
                    known_single_word,
                    scratch,
                )
            } else {
                let segment_params = ShapeRunParams {
                    text: &text[segment.start..segment.end],
                    source_offset: segment_offset,
                    ..params
                };
                if features.unicase_small_caps {
                    let mut segment_features = features.clone();
                    segment_features.caps = CapsMode::Normal;
                    segment_features.unicase_small_caps = false;
                    self.measure_run_advance_split_plain(
                        segment_params,
                        &segment_features,
                        trim,
                        known_single_word,
                        scratch,
                    )
                } else {
                    self.measure_run_advance_split_plain(
                        segment_params,
                        features,
                        trim,
                        known_single_word,
                        scratch,
                    )
                }
            };
            total += segment_total;
            trailing += segment_trailing;
        }
        Some((total, trailing))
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
    ) -> Option<(WordShapeKey, u64)> {
        let (key, variation) = self.cache_entry_params(joined, features, false)?;
        let tag = context_key(context);
        Some(((key ^ tag).wrapping_mul(WORD_KEY_MIX), variation ^ tag))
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

    /// Measure `(total_advance, trailing_advance)` of a run as [`Self::shape_run_in_context`]
    /// places it; without context this is [`Self::measure_run_advance_split`].
    #[inline]
    pub fn measure_run_advance_in_context(
        &mut self,
        params: ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        trim_local_offset: usize,
        known_single_word: bool,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        self.measure_run_advance_in_context_with_features(
            params,
            context,
            trim_local_offset,
            known_single_word,
            &ShapeFeatures::default(),
            scratch,
        )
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
        let resolved = self.resolve_caps_features(&params, features);
        let features = resolved.as_ref().unwrap_or(features);
        if features.caps != CapsMode::Normal
            && self.caps_synthesis_targets_for(&params, features).is_some()
        {
            return self.measure_run_advance_split_with_features(
                params,
                features,
                trim_local_offset,
                known_single_word,
                scratch,
            );
        }
        if context.is_empty() || params.text.is_empty() || !has_font_data(&params) {
            return self.measure_run_advance_split_with_features(
                params,
                features,
                trim_local_offset,
                known_single_word,
                scratch,
            );
        }
        let joined = self.join_context(params.text, context);
        let trim = trim_local_offset.min(params.text.len());
        let measured = self.measure_joined(params, context, &joined, trim, features, scratch);
        self.context_text = joined;
        measured
    }

    /// Measure through the advance cache, filling the glyph cache on a miss: the layout pass
    /// that follows a measurement needs the same glyphs, so the run is shaped only once.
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
            if let Some((advance, trailing)) =
                self.advance_cache
                    .lookup(key, &joined_params, trim, variation)
            {
                self.advance_cache.hits = self.advance_cache.hits.saturating_add(1);
                return (advance * scale, trailing * scale);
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
        let shaped = cache_entry.and_then(|(key, variation)| {
            let entry = self.cache.lookup(key, &joined_params, variation)?;
            Some((key, variation, entry))
        });
        let Some((key, variation, entry)) = shaped else {
            return (advance, trailing);
        };
        let unit_trailing = self.cache.trailing_advance(entry, trim, params.is_vertical);
        self.advance_cache.insert(
            key,
            &joined_params,
            trim,
            entry.advance,
            unit_trailing,
            variation,
        );
        (entry.advance * scale, unit_trailing * scale)
    }

    /// Measure the advance of a visible hyphen shaped with `params`.
    pub fn measure_hyphen_advance(
        &mut self,
        params: ShapeRunParams<'_>,
        scratch: &mut ShapedBuffer,
    ) -> f32 {
        self.measure_hyphen_advance_with_features(params, &ShapeFeatures::default(), scratch)
    }

    /// Measure the advance of a visible hyphen with extra shaping features.
    pub fn measure_hyphen_advance_with_features(
        &mut self,
        mut params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        scratch: &mut ShapedBuffer,
    ) -> f32 {
        params.text = "-";
        self.measure_run_advance_with_features(params, features, params.text.len(), scratch)
            .0
    }

    /// Shape a visible hyphen with `params` and append it to `out`.
    pub fn shape_hyphen(
        &mut self,
        params: ShapeRunParams<'_>,
        out: &mut ShapedBuffer,
    ) -> ShapedRun {
        self.shape_hyphen_with_features(params, &ShapeFeatures::default(), out)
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

    /// Measure total advance of one run without materializing glyphs into a buffer.
    /// Returns `(total_advance, trailing_advance)` where `trailing_advance` covers
    /// bytes at or after `trim_local_offset` (relative to `params.text`).
    #[inline]
    pub fn measure_run_advance(
        &mut self,
        params: ShapeRunParams<'_>,
        trim_local_offset: usize,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        self.measure_run_advance_with_features(
            params,
            &ShapeFeatures::default(),
            trim_local_offset,
            scratch,
        )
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
        self.measure_run_advance_split_with_features(
            params,
            features,
            trim_local_offset,
            false,
            scratch,
        )
    }

    /// Measure total advance of one run, skipping the whitespace scan when the
    /// caller already split `params.text` at every whitespace byte.
    #[inline]
    pub fn measure_run_advance_split(
        &mut self,
        params: ShapeRunParams<'_>,
        trim_local_offset: usize,
        known_single_word: bool,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        self.measure_run_advance_split_with_features(
            params,
            &ShapeFeatures::default(),
            trim_local_offset,
            known_single_word,
            scratch,
        )
    }

    /// Measure total advance of one run with extra features and split hint.
    #[inline]
    pub fn measure_run_advance_split_with_features(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim_local_offset: usize,
        known_single_word: bool,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        let resolved = self.resolve_caps_features(&params, features);
        let features = resolved.as_ref().unwrap_or(features);
        if features.caps != CapsMode::Normal {
            if let Some(measured) = self.measure_synthetic_caps(
                params,
                features,
                trim_local_offset,
                known_single_word,
                scratch,
            ) {
                return measured;
            }
        }
        self.measure_run_advance_split_plain(
            params,
            features,
            trim_local_offset,
            known_single_word,
            scratch,
        )
    }

    fn measure_run_advance_split_plain(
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
        if let Some((unit_advance, unit_trailing)) =
            self.advance_cache
                .lookup(key, &params, trim_local_offset, variation)
        {
            self.advance_cache.hits = self.advance_cache.hits.saturating_add(1);
            let scale = params.font_size_px;
            return (unit_advance * scale, unit_trailing * scale);
        }
        if let Some(entry) = self.cache.lookup(key, &params, variation) {
            self.cache.hits = self.cache.hits.saturating_add(1);
            let unit_trailing = if trim_local_offset >= params.text.len() {
                0.0
            } else {
                self.cache
                    .trailing_advance(entry, trim_local_offset, params.is_vertical)
            };
            self.advance_cache.insert(
                key,
                &params,
                trim_local_offset,
                entry.advance,
                unit_trailing,
                variation,
            );
            let scale = params.font_size_px;
            return (entry.advance * scale, unit_trailing * scale);
        }
        self.advance_cache.misses = self.advance_cache.misses.saturating_add(1);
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
        scratch.glyphs.truncate(mark);
        scratch.runs.truncate(run_mark);
        self.advance_cache.insert(
            key,
            &params,
            trim_local_offset,
            unit_advance,
            unit_trailing,
            variation,
        );
        let scale = params.font_size_px;
        (unit_advance * scale, unit_trailing * scale)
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
        self.shape_run_with_features(params, features, scratch);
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
        self.advance_cache.clear();
        self.plan_cache.clear();
        self.font_cache.clear();
        self.last_font = None;
        self.base_font_cache.clear();
        self.base_axes = None;
        self.buffer = Buffer::new();
        self.pair_cache = FxHashMap::default();
        self.ascii_tables.clear();
        self.ascii_last_slot = 0;
        self.context_text = String::new();
    }

    /// Return the number of cached word shapes.
    pub fn cache_len(&self) -> usize {
        self.cache.entries.len() + self.advance_cache.entries.len()
    }
    /// Return the number of word-shape cache hits and ASCII fast-path hits.
    pub fn cache_hits(&self) -> u64 {
        self.cache
            .hits
            .saturating_add(self.advance_cache.hits)
            .saturating_add(self.ascii_hits)
    }
    /// Return the number of word-shape cache misses.
    pub fn cache_misses(&self) -> u64 {
        self.cache.misses.saturating_add(self.advance_cache.misses)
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
    ) -> Option<(WordShapeKey, u64)> {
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
        let variation = self.variation_key(params) ^ features_key(features);
        Some((word_shape_key(params, text, variation), variation))
    }

    fn base_font_for(&mut self, params: &ShapeRunParams<'_>) -> &BaseFontEntry {
        let key = (params.font_id, params.font_generation, params.face_index);
        if !self.base_font_cache.contains_key(&key) {
            if self.base_font_cache.len() >= 16 {
                self.base_font_cache.clear();
                self.base_axes = None;
                self.font_cache.clear();
                self.last_font = None;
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
        if !self.font_cache.contains_key(&font_key) {
            if self.font_cache.len() >= 16 {
                self.font_cache.clear();
                self.last_font = None;
            }
            let base = self
                .base_font_cache
                .get(&base_key)
                .and_then(|entry| entry.font.as_ref())?;
            let instance = apply_variations(base, params, has_wght, has_opsz);
            self.font_cache.insert(font_key, instance);
        }
        let units = self.font_cache.get(&font_key).map_or(0, Font::units_per_em);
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
            || *features != ShapeFeatures::default()
            || !has_font_data(params)
        {
            return false;
        }
        let bytes = params.text.as_bytes();
        !bytes.is_empty()
            && bytes
                .iter()
                .all(|&byte| byte >= ASCII_MIN && byte <= ASCII_MAX)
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
    ) -> Option<(usize, u16, FontKey)> {
        #[cfg(test)]
        if self.ascii_disabled {
            return None;
        }
        if !Self::ascii_eligible(params, features) {
            return None;
        }
        let (font_key, units_per_em) = self.font_instance(params)?;
        if units_per_em == 0 {
            return None;
        }
        let slot = self.ascii_table_slot(params, font_key)?;
        Some((slot, units_per_em, font_key))
    }

    /// Shape a pure ASCII horizontal run, scaled and spaced unless unit_only.
    fn shape_ascii_run(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
        unit_only: bool,
    ) -> Option<f32> {
        let (slot, units_per_em, font_key) = self.ascii_prepare(&params, features)?;
        let bytes = params.text.as_bytes();
        let unit_scale = 1.0 / f32::from(units_per_em);
        let scale = if unit_only { 1.0 } else { params.font_size_px };
        let source_offset = params.source_offset;
        let spacing_active =
            !unit_only && (params.letter_spacing != 0.0 || params.word_spacing != 0.0);
        let check_grapheme = params.letter_spacing != 0.0;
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
        let mut prev_pair = 0i16;
        for (index, &byte) in bytes.iter().enumerate() {
            if !(ASCII_MIN..=ASCII_MAX).contains(&byte) || table.is_slow(byte) {
                out.glyphs.truncate(mark);
                return None;
            }
            let next_pair = match bytes.get(index + 1) {
                Some(&next) => {
                    let mut value = table.pair(byte, next);
                    if value == PAIR_SLOW {
                        out.glyphs.truncate(mark);
                        return None;
                    }
                    if value == PAIR_NEW {
                        let Some(font) = font_cache.get(&font_key) else {
                            out.glyphs.truncate(mark);
                            return None;
                        };
                        let Some(learned) = ascii_pair_value(
                            font, buffer, plan_cache, &params, features, font_key.3, &*table, index,
                        ) else {
                            out.glyphs.truncate(mark);
                            return None;
                        };
                        value = learned;
                        table.set_pair(byte, next, value);
                        if value == PAIR_SLOW {
                            out.glyphs.truncate(mark);
                            return None;
                        }
                    }
                    value
                }
                None => 0,
            };
            let units = table.advance(byte) + i32::from(next_pair);
            let flags = u8::from(prev_pair != 0) * FLAG_UNSAFE_TO_BREAK;
            prev_pair = next_pair;
            let cluster = source_offset.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
            let unit_advance = units as f32 * unit_scale;
            let mut x_advance = unit_advance * scale;
            if spacing_active {
                let is_new_cluster = last_cluster != Some(cluster);
                if is_new_cluster {
                    last_cluster = Some(cluster);
                }
                let local_cluster = cluster.saturating_sub(source_offset);
                let is_grapheme_start = !check_grapheme
                    || usize::try_from(local_cluster).is_ok_and(|local| local <= bytes.len());
                if is_new_cluster && is_grapheme_start {
                    let ch_byte = usize::try_from(local_cluster)
                        .ok()
                        .and_then(|local| bytes.get(local).copied());
                    let mut spacing = params.letter_spacing;
                    if ch_byte == Some(b' ') {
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
        let (slot, units_per_em, font_key) = self.ascii_prepare(params, features)?;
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
    let mut hash = 0u64;
    hash =
        (hash.rotate_left(5) ^ u64::from(caps_mode_code(features.caps))).wrapping_mul(WORD_KEY_MIX);
    if features.synthetic_caps {
        hash = (hash.rotate_left(5) ^ 2).wrapping_mul(WORD_KEY_MIX);
    }
    if features.small_caps {
        hash = (hash.rotate_left(5) ^ 1).wrapping_mul(WORD_KEY_MIX);
    }
    if features.unicase_small_caps {
        hash = (hash.rotate_left(5) ^ 4).wrapping_mul(WORD_KEY_MIX);
    }
    if let Some(language) = &features.language {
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
    let Some(offset) = data.get(6..8).and_then(read_be_u16) else {
        return false;
    };
    let Some(record_start) = offset.checked_add(2) else {
        return false;
    };
    let Some(count) = data.get(offset..record_start).and_then(read_be_u16) else {
        return false;
    };
    (0..count).any(|index| {
        let record = record_start + index * 6;
        data.get(record..record + 4) == Some(&tag[..])
    })
}

fn read_be_u16(bytes: &[u8]) -> Option<usize> {
    let pair = bytes.get(0..2)?;
    Some(usize::from(u16::from_be_bytes([pair[0], pair[1]])))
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
        let synth = text[start..end]
            .chars()
            .any(|ch| char_caps_synthesized(ch, lower_synth, upper_synth));
        match segments.last_mut() {
            Some(last) if last.synth == synth => last.end = end,
            _ => segments.push(CapsSegment { start, end, synth }),
        }
    }
    segments
}

fn char_caps_synthesized(ch: char, lower_synth: bool, upper_synth: bool) -> bool {
    if ch.is_lowercase() {
        lower_synth
    } else if ch.is_uppercase() {
        upper_synth
    } else {
        false
    }
}

/// Uppercase `text` and record where each source byte starts in the result.
fn uppercase_with_map(text: &str) -> (String, Vec<(u32, u32)>) {
    case_map(text, |ch| ch.to_uppercase())
}

/// Lowercase `text` and record where each source byte starts in the result.
fn lowercase_with_map(text: &str) -> (String, Vec<(u32, u32)>) {
    case_map(text, |ch| ch.to_lowercase())
}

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
    if params.text.is_ascii() {
        let base = FALLBACK_ADVANCE_RATIO * params.font_size_px;
        return measure_ascii_fallback_advance(params, base, trim_local_offset);
    }
    measure_unicode_fallback_advance(params, trim_local_offset)
}

fn measure_ascii_fallback_advance(
    params: &ShapeRunParams<'_>,
    base: f32,
    trim_local_offset: usize,
) -> (f32, f32) {
    let len = params.text.len();
    let trailing_bytes = len.saturating_sub(trim_local_offset);
    let char_advance = if params.letter_spacing == 0.0 {
        base
    } else {
        base + params.letter_spacing
    };
    if params.word_spacing == 0.0 {
        return (
            char_advance * len as f32,
            char_advance * trailing_bytes as f32,
        );
    }
    let bytes = params.text.as_bytes();
    let spaces = bytes.iter().filter(|&&byte| byte == b' ').count();
    let trailing_spaces = bytes[len - trailing_bytes..]
        .iter()
        .filter(|&&byte| byte == b' ')
        .count();
    let total = char_advance * len as f32 + params.word_spacing * spaces as f32;
    let trailing =
        char_advance * trailing_bytes as f32 + params.word_spacing * trailing_spaces as f32;
    (total, trailing)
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
    text.grapheme_indices(true).flat_map(|(start, grapheme)| {
        let is_one_glyph = is_one_wide_glyph(grapheme);
        grapheme.char_indices().map(move |(local, ch)| {
            let ratio = match (is_one_glyph, local) {
                (true, 0) => FALLBACK_WIDE_RATIO,
                (true, _) => 0.0,
                (false, _) => fallback_ratio(ch),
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

fn measure_unicode_fallback_advance(
    params: &ShapeRunParams<'_>,
    trim_local_offset: usize,
) -> (f32, f32) {
    let has_spacing = params.letter_spacing != 0.0 || params.word_spacing != 0.0;
    let mut total = 0.0;
    let mut trailing = 0.0;
    for unit in fallback_chars(params.text) {
        let is_start = params.letter_spacing == 0.0 || unit.starts_grapheme;
        let spacing = if has_spacing && is_start && !is_spacing_skippable(unit.ch) {
            let word = if is_word_space(Some(unit.ch)) {
                params.word_spacing
            } else {
                0.0
            };
            params.letter_spacing + word
        } else {
            0.0
        };
        let adv = unit.ratio * params.font_size_px + spacing;
        total += adv;
        if unit.offset >= trim_local_offset {
            trailing += adv;
        }
    }
    (total, trailing)
}
fn shape_fallback_units(params: &ShapeRunParams<'_>, out: &mut ShapedBuffer) -> f32 {
    let mark = out.glyphs.len();
    let mut advance = 0.0;
    if params.text.is_ascii() {
        for (offset, ch) in params.text.char_indices() {
            advance += push_fallback_unit_glyph(out, params, offset, ch, FALLBACK_ADVANCE_RATIO);
        }
    } else {
        for unit in fallback_chars(params.text) {
            advance += push_fallback_unit_glyph(out, params, unit.offset, unit.ch, unit.ratio);
        }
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

fn by_span_cluster(a: &(u32, f32, f32), b: &(u32, f32, f32)) -> std::cmp::Ordering {
    a.0.cmp(&b.0)
}

/// Return the UTF-8 byte offset nearest `target_x` in a shaped run.
pub fn byte_offset_at_x(glyphs: &[ShapedGlyph], text: &str, target_x: f32, is_rtl: bool) -> usize {
    if glyphs.is_empty() || text.is_empty() {
        return if is_rtl { text.len() } else { 0 };
    }
    let mut spans: Vec<(u32, f32, f32)> = Vec::new();
    let mut pen = 0.0f32;
    for glyph in glyphs {
        let x0 = pen;
        let x1 = pen + glyph.x_advance;
        pen = x1;
        if let Some(span) = spans.iter_mut().find(|span| span.0 == glyph.cluster) {
            span.1 = span.1.min(x0);
            span.2 = span.2.max(x1);
            continue;
        }
        spans.push((glyph.cluster, x0, x1));
    }
    let compare: fn(&(u32, f32, f32), &(u32, f32, f32)) -> std::cmp::Ordering = by_span_cluster;
    spans.sort_by(compare);
    let start_x = |span: &(u32, f32, f32)| if is_rtl { span.2 } else { span.1 };
    let end_x = |span: &(u32, f32, f32)| if is_rtl { span.1 } else { span.2 };
    let last = spans.last().copied();
    let mut candidates: Vec<(f32, usize)> = Vec::new();
    for boundary in grapheme_boundaries(text) {
        let boundary = boundary as usize;
        if boundary >= text.len() {
            if let Some(span) = last {
                candidates.push((end_x(&span), text.len()));
            }
            continue;
        }
        if let Some(span) = spans.iter().find(|span| span.0 == boundary as u32) {
            candidates.push((start_x(span), boundary));
        }
    }
    if candidates.is_empty() {
        return if is_rtl { text.len() } else { 0 };
    }
    candidates
        .into_iter()
        .min_by(|(ax, aoff), (bx, boff)| {
            (ax - target_x)
                .abs()
                .total_cmp(&(bx - target_x).abs())
                .then_with(|| aoff.cmp(boff))
        })
        .map(|(_, offset)| offset)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{
        build_unit_glyph, byte_offset_at_x, contains_whitespace, features_key, shape_features,
        ShapedBuffer, ShapedGlyph, ShapeFeatures, ShapeRunOptions, ShapeRunParams, Shaper,
        WordShapeCache,
    };
    use crate::fonts::{FontFaceDescriptors, FontRegistry, FontStyle, GenericFamily};
    use harfrust::{
        shape, Buffer, Direction, Font, GlyphInfo, GlyphPosition, ShapeOptions, ShapePlan,
        ShaperFont,
    };
    use linebender_resource_handle::Blob;
    use std::mem::size_of;

    fn params<'a>(text: &'a str) -> ShapeRunParams<'a> {
        ShapeRunParams {
            font_id: 1,
            font_generation: 1,
            font_bytes: &[],
            font_blob: None,
            face_index: 0,
            font_size_px: 10.0,
            text,
            source_offset: 0,
            is_rtl: false,
            is_vertical: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            options: ShapeRunOptions::default(),
        }
    }
    fn shape_one(shaper: &mut Shaper, params: ShapeRunParams<'_>) -> ShapedBuffer {
        let mut out = ShapedBuffer::default();
        shaper.shape_run(params, &mut out);
        out
    }
    #[test]
    fn fallback_shapes_ascii_utf8_and_clusters() {
        assert!(size_of::<ShapedGlyph>() <= 28);
        let mut shaper = Shaper::new();
        let mut p = params("ab");
        p.source_offset = 100;
        let out = shape_one(&mut shaper, p);
        assert_eq!(out.glyphs.len(), 2);
        assert_eq!(out.glyphs[0].glyph_id, u32::from('a'));
        assert_eq!((out.glyphs[0].cluster, out.glyphs[1].cluster), (100, 101));
        assert_eq!(out.glyphs[0].x_advance, 6.0);
        assert_eq!(out.runs[0].source_start, 100);
        assert_eq!(out.runs[0].source_end, 102);
        let utf8 = shape_one(&mut shaper, params("éx"));
        assert_eq!((utf8.glyphs[0].cluster, utf8.glyphs[1].cluster), (0, 2));
        assert_eq!(utf8.runs[0].source_end, 3);
        let mut slice_params = params("ab");
        slice_params.source_offset = 5;
        let out = shape_one(&mut shaper, slice_params);
        let run = out.runs[0];
        let range = out.source_range_for_glyph_slice(run.glyph_start, run.glyph_len);
        assert_eq!(range, Some((5, 7)));
        assert_eq!(out.source_range_for_glyph_slice(0, 1), Some((5, 6)));
        assert_eq!(out.source_range_for_glyph_slice(0, 0), None);
    }
    #[test]
    fn fallback_shapes_rtl_vertical_and_spacing() {
        let mut shaper = Shaper::new();
        let mut rtl = params("abc");
        rtl.is_rtl = true;
        let out = shape_one(&mut shaper, rtl);
        assert!(out.runs[0].is_rtl);
        assert_eq!(out.glyphs[0].glyph_id, u32::from('c'));
        assert_eq!((out.glyphs[0].cluster, out.glyphs[2].cluster), (2, 0));
        let mut vertical = params("ab");
        vertical.is_vertical = true;
        let out = shape_one(&mut shaper, vertical);
        assert!(out.runs[0].is_vertical);
        assert_eq!(out.glyphs[0].x_advance, 0.0);
        assert_eq!(out.glyphs[0].y_advance, 6.0);
        assert_eq!(out.total_advance(), 12.0);
        let mut spaced = params("a b");
        spaced.letter_spacing = 1.0;
        spaced.word_spacing = 3.0;
        let out = shape_one(&mut shaper, spaced);
        let advances: Vec<f32> = out.glyphs.iter().map(|glyph| glyph.x_advance).collect();
        assert_eq!(advances, vec![7.0, 10.0, 7.0]);
        assert_eq!(out.runs[0].advance, 24.0);
    }
    #[test]
    fn hyphen_measure_and_shape_match_dash() {
        let mut shaper = Shaper::new();
        let mut scratch = ShapedBuffer::default();
        let mut p = params("aaa-bbb");
        p.source_offset = 4;
        let advance = shaper.measure_hyphen_advance(p, &mut scratch);
        let dash = shape_one(&mut shaper, params("-"));
        assert!(advance > 0.0);
        assert_eq!(advance, dash.runs[0].advance);
        let mut out = ShapedBuffer::default();
        let run = shaper.shape_hyphen(p, &mut out);
        assert_eq!(run.source_start, 4);
        assert_eq!(run.source_end, 5);
        assert_eq!(run.advance, advance);
        assert_eq!(out.glyphs.len(), 1);
        assert_eq!(out.glyphs[0].glyph_id, u32::from('-'));
        assert_eq!(out.glyphs[0].cluster, 4);
    }
    #[test]
    fn hyphen_measure_and_shape_with_real_font() {
        let font_bytes = real_font_bytes("Arimo.ttf");
        let mut shaper = Shaper::new();
        let mut scratch = ShapedBuffer::default();
        let mut p = params("aaa");
        p.font_id = 7;
        p.font_bytes = &font_bytes;
        p.font_size_px = 16.0;
        let advance = shaper.measure_hyphen_advance(p, &mut scratch);
        let mut out = ShapedBuffer::default();
        let run = shaper.shape_hyphen(p, &mut out);
        assert!(advance > 0.0);
        assert!((advance - run.advance).abs() < 1e-4);
        assert_eq!(run.glyph_len, 1);
    }
    fn measure_and_shape(
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        trim_local: usize,
    ) -> ((f32, f32), (f32, f32)) {
        let mut scratch = ShapedBuffer::default();
        let measured = shaper.measure_run_advance(params, trim_local, &mut scratch);
        let shaped = shape_one(shaper, params);
        let total: f32 = shaped.runs.iter().map(|run| run.advance).sum();
        let trim_abs = params
            .source_offset
            .saturating_add(u32::try_from(trim_local).unwrap_or(u32::MAX));
        let trailing: f32 = shaped
            .glyphs
            .iter()
            .filter(|glyph| glyph.cluster >= trim_abs)
            .map(|glyph| {
                if params.is_vertical {
                    glyph.y_advance
                } else {
                    glyph.x_advance
                }
            })
            .sum();
        (measured, (total, trailing))
    }
    #[test]
    fn measure_run_advance_split_matches_unsplit_and_negative_control() {
        let mut shaper = Shaper::new();
        let mut scratch = ShapedBuffer::default();
        let texts = ["a", "ab", "hello", "caf\u{e9}", "你好", "hello "];
        for &text in &texts {
            for trim in [text.len(), text.len().min(2)] {
                let mut p = params(text);
                p.source_offset = 4;
                let split = shaper.measure_run_advance_split(p, trim, true, &mut scratch);
                let unsplit = shaper.measure_run_advance(p, trim, &mut scratch);
                assert_eq!(split, unsplit, "{text:?} trim={trim}");
            }
        }
        let mut words = params("two words");
        words.source_offset = 4;
        assert!(shaper.cache_key_for(&words).is_none());
        assert!(shaper.cache_key_for_inner(&words, false).is_none());
        assert!(shaper.cache_key_for_inner(&words, true).is_some());
        let mut empty = params("");
        empty.source_offset = 4;
        assert!(shaper.cache_key_for_inner(&empty, true).is_none());
        let mut spaced = params("hi");
        spaced.source_offset = 4;
        spaced.letter_spacing = 0.5;
        assert!(shaper.cache_key_for_inner(&spaced, true).is_none());
    }

    #[test]
    fn measure_run_advance_matches_fallback_shaping() {
        let texts = [
            "",
            "a",
            "ab",
            "hello world",
            "The quick brown fox",
            "é",
            "café x",
            "你好 世界",
        ];
        let spacing = [(0.0, 0.0), (0.5, 0.0), (0.0, 0.25), (0.5, 0.25)];
        for &text in &texts {
            for &(letter_spacing, word_spacing) in &spacing {
                for trim_local in [0, 1, 3, text.len(), text.len() + 4] {
                    let mut shaper = Shaper::with_cache_cap(0);
                    let mut p = params(text);
                    p.letter_spacing = letter_spacing;
                    p.word_spacing = word_spacing;
                    let (measured, shaped) = measure_and_shape(&mut shaper, p, trim_local);
                    assert_eq!(
                        measured, shaped,
                        "text={text:?} spacing=({letter_spacing}, {word_spacing}) trim={trim_local}"
                    );
                }
            }
        }
        let mut vertical = params("a b");
        vertical.is_vertical = true;
        vertical.letter_spacing = 0.5;
        vertical.word_spacing = 0.25;
        let mut shaper = Shaper::with_cache_cap(0);
        assert_eq!(
            measure_and_shape(&mut shaper, vertical, 2).0,
            measure_and_shape(&mut shaper, vertical, 2).1
        );
    }
    #[test]
    fn fallback_width_follows_unicode_properties() {
        let widths = [
            ("a", 6.0),
            ("\u{e9}", 6.0),
            ("\u{5d0}", 6.0),
            ("\u{e01}", 6.0),
            ("\u{303f}", 6.0),
            ("\u{2764}", 6.0),
            ("\u{1f1f5}", 6.0),
            ("\u{4e00}", 10.0),
            ("\u{3042}", 10.0),
            ("\u{3000}", 10.0),
            ("\u{ff21}", 10.0),
            ("\u{ff60}", 10.0),
            ("\u{d55c}", 10.0),
            ("\u{20000}", 10.0),
            ("\u{1f600}", 10.0),
            ("\u{ff61}", 5.0),
            ("\u{ff71}", 5.0),
            ("\u{ff76}\u{ff9e}", 10.0),
            ("\u{ffa1}", 5.0),
            ("\u{ad}", 0.0),
            ("\u{200b}", 0.0),
            ("\u{feff}", 0.0),
            ("\u{301}", 0.0),
            ("e\u{301}", 6.0),
            ("a\u{20dd}", 6.0),
            ("\u{e01}\u{e34}\u{e48}", 6.0),
            ("\u{915}\u{941}", 6.0),
            ("\u{915}\u{93f}", 12.0),
            ("\u{4e00}\u{e0100}", 10.0),
            ("\u{304b}\u{3099}", 10.0),
            ("\u{1112}\u{1161}\u{11ab}", 10.0),
            ("\u{2764}\u{fe0f}", 10.0),
            ("1\u{fe0f}\u{20e3}", 10.0),
            ("\u{261d}\u{1f3fd}", 10.0),
            ("\u{1f44d}\u{1f3fd}", 10.0),
            ("\u{26f9}\u{200d}\u{2642}", 10.0),
            ("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}", 10.0),
            ("\u{1f1f5}\u{1f1f9}\u{1f1ef}\u{1f1f5}", 20.0),
        ];
        let mut shaper = Shaper::new();
        for (text, width) in widths {
            for (is_rtl, is_vertical) in [(false, false), (true, false), (false, true)] {
                let mut p = params(text);
                p.is_rtl = is_rtl;
                p.is_vertical = is_vertical;
                let out = shape_one(&mut shaper, p);
                let x: f32 = out.glyphs.iter().map(|glyph| glyph.x_advance).sum();
                let y: f32 = out.glyphs.iter().map(|glyph| glyph.y_advance).sum();
                let expected = if is_vertical {
                    (0.0, width)
                } else {
                    (width, 0.0)
                };
                assert_eq!((x, y), expected, "{text:?} rtl={is_rtl}");
                assert_eq!(out.total_advance(), width, "{text:?} rtl={is_rtl}");
            }
        }
    }
    #[test]
    fn fallback_measure_matches_shape_over_mixed_scripts() {
        let texts = [
            "ab \u{6f22}\u{5b57}\u{3000}\u{304b}\u{3099} \u{ff76}\u{ff9e} \u{d55c}z",
            "e\u{301} \u{e01}\u{e34}\u{e48}\u{200b}\u{1112}\u{1161}\u{11ab} \u{915}\u{93f}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} \u{1f1f5}\u{1f1f9} \u{2764}\u{fe0f}!",
            "\u{5e9}\u{5b8}\u{5dc} \u{639}\u{64e}\u{631}\u{a0}\u{6f22}\u{200f} 12",
        ];
        let spacing = [(0.0, 0.0), (0.5, 0.0), (0.0, 0.25), (-1.0, 0.25)];
        let axes = [(false, false), (true, false), (false, true)];
        let mut shaper = Shaper::with_cache_cap(0);
        for text in texts {
            for (letter_spacing, word_spacing) in spacing {
                for (is_rtl, is_vertical) in axes {
                    let p = ShapeRunParams {
                        is_rtl,
                        is_vertical,
                        letter_spacing,
                        word_spacing,
                        ..params(text)
                    };
                    for trim_local in 0..=text.len() {
                        let (measured, shaped) = measure_and_shape(&mut shaper, p, trim_local);
                        assert_eq!(measured, shaped, "trim={trim_local} {p:?}");
                    }
                }
            }
        }
    }
    #[test]
    fn contains_whitespace_matches_char_is_whitespace() {
        let samples = [
            "",
            "abc",
            "hello world",
            "a\tb",
            "a\nb",
            "a\u{b}b",
            "a\u{c}b",
            "a\rb",
            "a\u{a0}b",
            "a\u{2000}b",
            "caf\u{e9}",
            "caf\u{e9} x",
            "\u{200b}",
        ];
        for text in samples {
            assert_eq!(
                contains_whitespace(text),
                text.chars().any(char::is_whitespace),
                "{text:?}"
            );
        }
    }

    #[test]
    fn measure_run_advance_matches_real_font_shaping_and_caches() {
        let font_bytes = real_font_bytes("NotoSans.ttf");
        let mut shaper = Shaper::new();
        let mut p = params("caf\u{e9} ");
        p.font_id = 7;
        p.font_bytes = &font_bytes;
        p.font_size_px = 16.0;
        let mut scratch = ShapedBuffer::default();
        let first = shaper.measure_run_advance(p, 5, &mut scratch);
        assert_eq!(shaper.cache.entries.len(), 0);
        assert_eq!(shaper.advance_cache.entries.len(), 1);
        assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (0, 1));
        let second = shaper.measure_run_advance(p, 5, &mut scratch);
        assert_eq!(first, second);
        assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (1, 1));
        assert_eq!(shaper.cache_len(), 1);
        let shaped = shape_one(&mut shaper, p);
        let total: f32 = shaped.runs.iter().map(|run| run.advance).sum();
        let trailing: f32 = shaped
            .glyphs
            .iter()
            .filter(|glyph| glyph.cluster >= 5)
            .map(|glyph| glyph.x_advance)
            .sum();
        assert!((first.0 - total).abs() < 1e-4, "{first:?} vs {total}");
        assert!((first.1 - trailing).abs() < 1e-4, "{first:?} vs {trailing}");
        let other_trim = shaper.measure_run_advance(p, 2, &mut scratch);
        let expected_trailing: f32 = shaped
            .glyphs
            .iter()
            .filter(|glyph| glyph.cluster >= 2)
            .map(|glyph| glyph.x_advance)
            .sum();
        assert!((other_trim.0 - total).abs() < 1e-4);
        assert!((other_trim.1 - expected_trailing).abs() < 1e-4);
        let no_trailing = shaper.measure_run_advance(p, p.text.len(), &mut scratch);
        assert_eq!(no_trailing.1, 0.0);
        assert_eq!(shaper.cache.entries.len(), 1);
        shaper.release_scratch();
        assert_eq!(shaper.cache_len(), 0);
        assert_eq!(shaper.advance_cache.entries.len(), 0);
    }

    #[test]
    fn word_cache_hits_caps_and_invalidates() {
        let mut shaper = Shaper::with_cache_cap(2);
        shape_one(&mut shaper, params("hi"));
        assert_eq!((shaper.cache_len(), shaper.cache_misses()), (1, 1));
        shape_one(&mut shaper, params("hi"));
        assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (1, 1));
        shape_one(&mut shaper, params("no"));
        shape_one(&mut shaper, params("up"));
        shape_one(&mut shaper, params("hi"));
        assert_eq!((shaper.cache_len(), shaper.cache_misses()), (2, 4));
        let mut shifted = params("up");
        shifted.source_offset = 40;
        let out = shape_one(&mut shaper, shifted);
        assert_eq!(shaper.cache_hits(), 2);
        assert_eq!((out.glyphs[0].cluster, out.glyphs[1].cluster), (40, 41));
        let mut next_generation = params("up");
        next_generation.font_generation = 2;
        shape_one(&mut shaper, next_generation);
        assert_eq!((shaper.cache_len(), shaper.cache_misses()), (2, 5));
    }
    #[test]
    fn word_cache_keys_verify_font_and_direction_fields() {
        let mut shaper = Shaper::new();
        let base = params("hello");
        let variants = [
            ShapeRunParams { font_id: 2, ..base },
            ShapeRunParams {
                font_generation: 2,
                ..base
            },
            ShapeRunParams {
                is_rtl: true,
                ..base
            },
            ShapeRunParams {
                is_vertical: true,
                ..base
            },
        ];
        let base_key = shaper.cache_key_for(&base).expect("cacheable");
        for &variant in &variants {
            let variant_key = shaper.cache_key_for(&variant).expect("cacheable");
            assert_ne!(base_key, variant_key);
        }
        let mut out = ShapedBuffer::default();
        shaper.shape_run(base, &mut out);
        for &variant in &variants {
            shaper.shape_run(variant, &mut out);
        }
        assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (0, 5));
        assert_eq!(shaper.cache.entries.len(), 5);
        shaper.shape_run(base, &mut out);
        for &variant in &variants {
            shaper.shape_run(variant, &mut out);
        }
        assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (5, 5));
        let base_variation = shaper.variation_key(&base);
        assert!(shaper
            .cache
            .lookup(base_key, &base, base_variation)
            .is_some());
        for &variant in &variants {
            let variation = shaper.variation_key(&variant);
            assert!(shaper.cache.lookup(base_key, &variant, variation).is_none());
        }
        shaper
            .advance_cache
            .insert(base_key, &base, 0, 1.0, 0.5, base_variation);
        assert!(shaper
            .advance_cache
            .lookup(base_key, &base, 0, base_variation)
            .is_some());
        for &variant in &variants {
            let variation = shaper.variation_key(&variant);
            assert!(shaper
                .advance_cache
                .lookup(base_key, &variant, 0, variation)
                .is_none());
        }
    }

    #[test]
    fn word_cache_skips_ineligible_text_and_releases() {
        let mut shaper = Shaper::with_cache_cap(4);
        shape_one(&mut shaper, params("two words"));
        let long = "a".repeat(65);
        shape_one(&mut shaper, params(&long));
        let mut spaced = params("hi");
        spaced.letter_spacing = 0.5;
        shape_one(&mut shaper, spaced);
        assert_eq!((shaper.cache_len(), shaper.cache_misses()), (0, 0));
        shape_one(&mut shaper, params("hi"));
        assert_eq!(shaper.cache_len(), 1);
        shaper.release_scratch();
        assert_eq!(shaper.cache_len(), 0);
        shape_one(&mut shaper, params("hi"));
        assert_eq!((shaper.cache_misses(), shaper.cache_hits()), (2, 0));
        let mut zero = Shaper::with_cache_cap(0);
        shape_one(&mut zero, params("hi"));
        assert_eq!(zero.cache_len(), 0);
    }
    fn real_font_bytes(name: &str) -> Vec<u8> {
        let candidates = [
            format!("packages/engine/public/fonts/{name}"),
            format!("../engine/public/fonts/{name}"),
        ];
        candidates
            .iter()
            .find_map(|path| std::fs::read(path).ok())
            .unwrap_or_else(|| panic!("test font {name} is missing"))
    }
    #[test]
    fn real_font_shapes_when_available() {
        let font_bytes = real_font_bytes("Arimo.ttf");
        let mut shaper = Shaper::new();
        let mut p = params("abc");
        p.font_id = 7;
        p.font_bytes = &font_bytes;
        p.font_size_px = 16.0;
        let out = shape_one(&mut shaper, p);
        assert_eq!(out.glyphs.len(), 3);
        assert!(out.total_advance() > 0.0 && out.glyphs.iter().all(|g| g.x_advance > 0.0));
        assert_ne!(out.glyphs[0].glyph_id, u32::from('a'));
        shape_one(&mut shaper, p);
        assert!(shaper.cache_hits() > 0);
    }
    #[test]
    fn real_font_word_cache_is_font_size_independent() {
        let font_bytes = real_font_bytes("NotoSans.ttf");
        let mut shaper = Shaper::new();
        let mut sized = Vec::new();
        for size in [12.0_f32, 16.0, 24.0] {
            let mut p = params("h\u{e9}llo");
            p.font_id = 7;
            p.font_bytes = &font_bytes;
            p.font_size_px = size;
            sized.push(shape_one(&mut shaper, p));
        }
        assert_eq!(
            (
                shaper.cache_len(),
                shaper.cache_hits(),
                shaper.cache_misses()
            ),
            (1, 2, 1)
        );
        assert_eq!(shaper.plan_cache.len(), 1);
        let base = &sized[0];
        for (size, out) in [16.0_f32, 24.0].into_iter().zip(&sized[1..]) {
            let scale = size / 12.0;
            assert_eq!(out.glyphs.len(), base.glyphs.len());
            for (got, expected) in out.glyphs.iter().zip(&base.glyphs) {
                assert_eq!(got.glyph_id, expected.glyph_id);
                assert_eq!(got.cluster, expected.cluster);
                assert!((got.x_advance - expected.x_advance * scale).abs() < 1e-4);
                assert!((got.y_advance - expected.y_advance * scale).abs() < 1e-4);
            }
            assert!((out.total_advance() - base.total_advance() * scale).abs() < 1e-4);
        }
        shaper.release_scratch();
        assert!(shaper.plan_cache.is_empty());
    }
    #[test]
    fn cached_shape_plan_matches_uncached_shaping() {
        let font_bytes = real_font_bytes("NotoSans.ttf");
        let font = Font::new(font_bytes, 0).expect("font parses");
        let mut plain = Buffer::new();
        plain.push_str("hello");
        plain.set_direction(Direction::LeftToRight);
        plain.guess_segment_properties();
        shape(&ShaperFont::new(&font), &mut plain, ShapeOptions::new()).expect("uncached shape");
        let plan = ShapePlan::new(&font, plain.direction(), plain.script(), None, &[]);
        let mut planned = Buffer::new();
        planned.push_str("hello");
        planned.set_direction(Direction::LeftToRight);
        planned.guess_segment_properties();
        shape(
            &ShaperFont::new(&font),
            &mut planned,
            ShapeOptions::new().plan(Some(&plan)),
        )
        .expect("planned shape");
        assert_eq!(plain.glyph_infos().len(), planned.glyph_infos().len());
        let plain_pairs = plain
            .glyph_infos()
            .iter()
            .zip(plain.glyph_positions().iter());
        let planned_pairs = planned
            .glyph_infos()
            .iter()
            .zip(planned.glyph_positions().iter());
        for ((plain_info, plain_pos), (planned_info, planned_pos)) in plain_pairs.zip(planned_pairs)
        {
            assert_eq!(plain_info.glyph_id, planned_info.glyph_id);
            assert_eq!(plain_info.cluster, planned_info.cluster);
            assert_eq!(plain_pos.x_advance, planned_pos.x_advance);
            assert_eq!(plain_pos.y_advance, planned_pos.y_advance);
            assert_eq!(plain_pos.x_offset, planned_pos.x_offset);
            assert_eq!(plain_pos.y_offset, planned_pos.y_offset);
        }
    }

    #[test]
    fn vertical_shaping_advances_are_positive() {
        let font_bytes = real_font_bytes("Arimo.ttf");
        let mut shaper = Shaper::new();
        let mut p = params("ab");
        p.font_id = 7;
        p.font_bytes = &font_bytes;
        p.font_size_px = 16.0;
        p.is_vertical = true;
        let out = shape_one(&mut shaper, p);
        assert!(out.runs[0].advance > 0.0, "advance={}", out.runs[0].advance);
        assert!(out.glyphs.iter().all(|glyph| glyph.y_advance > 0.0));
    }

    #[test]
    fn vertical_runs_have_the_metrics_of_horizontal_runs() {
        let font_bytes = real_font_bytes("NotoSerif.ttf");
        let mut shaper = Shaper::new();
        let mut run = params("FAIL");
        run.font_id = 7;
        run.font_bytes = &font_bytes;
        run.font_size_px = 16.0;
        let across = shape_one(&mut shaper, run);
        run.is_vertical = true;
        let down = shape_one(&mut shaper, run);
        assert_eq!(across.runs[0].advance, down.runs[0].advance);
        for (a, d) in across.glyphs.iter().zip(&down.glyphs) {
            assert_eq!((a.x_offset, a.y_offset), (d.x_offset, d.y_offset));
        }
    }

    #[test]
    fn kerning_and_ligatures_can_be_disabled() {
        let font_bytes = real_font_bytes("NotoSans.ttf");
        let mut shaper = Shaper::new();
        let mut kerning_changed = false;
        for text in ["AV", "To", "WA", "Ta"] {
            let mut kerned = params(text);
            kerned.font_id = 9;
            kerned.font_bytes = &font_bytes;
            kerned.font_size_px = 16.0;
            let mut unkerned = kerned;
            unkerned.options.kerning = false;
            let with_kern = shape_one(&mut shaper, kerned);
            let without_kern = shape_one(&mut shaper, unkerned);
            assert!(without_kern.total_advance() >= with_kern.total_advance());
            kerning_changed |=
                (without_kern.total_advance() - with_kern.total_advance()).abs() > 1e-4;
            assert_ne!(
                shaper.cache_key_for(&kerned),
                shaper.cache_key_for(&unkerned)
            );
        }
        assert!(kerning_changed, "expected at least one kerning pair");

        let mut ligated_params = params("fi");
        ligated_params.font_id = 9;
        ligated_params.font_bytes = &font_bytes;
        ligated_params.font_size_px = 16.0;
        let ligated = shape_one(&mut shaper, ligated_params);
        let mut unligated_params = ligated_params;
        unligated_params.options.ligatures = false;
        let unligated = shape_one(&mut shaper, unligated_params);
        assert_eq!(unligated.glyphs.len(), 2);
        assert!(
            ligated.glyphs.len() < unligated.glyphs.len(),
            "expected fi ligature: {} glyphs",
            ligated.glyphs.len()
        );
        let mut spaced_params = ligated_params;
        spaced_params.letter_spacing = 1.0;
        let spaced = shape_one(&mut shaper, spaced_params);
        assert_eq!(spaced.glyphs.len(), 2);
    }

    #[test]
    fn letter_spacing_applies_once_per_grapheme_cluster() {
        let mut shaper = Shaper::with_cache_cap(0);
        let mut combining = params("q\u{0301}");
        combining.font_size_px = 10.0;
        combining.letter_spacing = 1.0;
        let out = shape_one(&mut shaper, combining);
        assert_eq!(out.runs[0].advance, 7.0);
        assert_eq!(out.glyphs[0].x_advance, 7.0);
        assert_eq!(out.glyphs[1].x_advance, 0.0);
        let (measured, shaped) = measure_and_shape(&mut shaper, combining, 0);
        assert_eq!(measured, shaped);

        for text in [
            "\u{6f22}\u{e0100}",
            "\u{1112}\u{1161}\u{11ab}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
            "\u{1f1f5}\u{1f1f9}",
        ] {
            let mut wide = params(text);
            wide.letter_spacing = 1.0;
            let out = shape_one(&mut shaper, wide);
            assert_eq!(out.runs[0].advance, 11.0, "{text:?}");
        }

        let mut ignorable = params("a\u{200e}b");
        ignorable.font_size_px = 10.0;
        ignorable.letter_spacing = 1.0;
        let out = shape_one(&mut shaper, ignorable);
        assert_eq!(out.runs[0].advance, 14.0);
        let marker = out
            .glyphs
            .iter()
            .find(|glyph| glyph.cluster == 1)
            .expect("format control glyph");
        assert_eq!(marker.x_advance, 0.0);
        let (measured, shaped) = measure_and_shape(&mut shaper, ignorable, 0);
        assert_eq!(measured, shaped);
    }

    #[test]
    fn word_spacing_applies_to_ascii_space_and_nbsp() {
        let mut shaper = Shaper::with_cache_cap(0);
        let mut nbsp = params("a\u{00a0}b");
        nbsp.font_size_px = 10.0;
        nbsp.word_spacing = 3.0;
        let out = shape_one(&mut shaper, nbsp);
        assert_eq!(out.runs[0].advance, 21.0);
        assert_eq!(out.glyphs[1].x_advance, 9.0);
        let (measured, shaped) = measure_and_shape(&mut shaper, nbsp, 0);
        assert_eq!(measured, shaped);
        let mut ascii = params("a b");
        ascii.font_size_px = 10.0;
        ascii.word_spacing = 3.0;
        let out = shape_one(&mut shaper, ascii);
        assert_eq!(out.runs[0].advance, 21.0);
    }

    #[test]
    fn build_unit_glyph_negates_harfrust_y_offset_for_both_directions() {
        let info = GlyphInfo::default();
        let mut position = GlyphPosition::default();
        position.x_advance = 500;
        position.y_advance = -1000;
        position.x_offset = 100;
        position.y_offset = 250;
        for is_vertical in [false, true] {
            let mut p = params("a");
            p.is_vertical = is_vertical;
            let glyph = build_unit_glyph(&info, &position, 0.001, &p);
            assert!((glyph.x_offset - 0.1).abs() < 1e-5);
            assert!((glyph.y_offset + 0.25).abs() < 1e-5, "{is_vertical}");
            let expected = if is_vertical { [0.0, 0.5] } else { [0.5, -1.0] };
            assert!((glyph.x_advance - expected[0]).abs() < 1e-5);
            assert!((glyph.y_advance - expected[1]).abs() < 1e-5);
        }
    }

    #[test]
    fn combining_acute_shapes_above_baseline_with_negative_y_offset() {
        let font_bytes = real_font_bytes("NotoSans.ttf");
        let mut shaper = Shaper::new();
        for is_vertical in [false, true] {
            let mut p = params("Q\u{0301}");
            p.font_id = 7;
            p.font_bytes = &font_bytes;
            p.font_size_px = 16.0;
            p.is_vertical = is_vertical;
            let out = shape_one(&mut shaper, p);
            let mark = out
                .glyphs
                .iter()
                .min_by(|a, b| a.y_offset.total_cmp(&b.y_offset))
                .expect("glyphs");
            assert!(
                mark.y_offset < 0.0,
                "vertical={is_vertical} y_offset={}",
                mark.y_offset
            );
        }
    }

    #[test]
    fn variation_key_ignores_absent_opsz_axis() {
        let font_bytes = real_font_bytes("NotoSans.ttf");
        let base = Font::new(font_bytes.clone(), 0).expect("font parses");
        let axes = base.axes();
        let has_wght = axes.get_by_tag(harfrust::Tag::new(b"wght")).is_some();
        let has_opsz = axes.get_by_tag(harfrust::Tag::new(b"opsz")).is_some();
        assert!(has_wght && !has_opsz, "expected wght-only variable font");
        let mut shaper = Shaper::new();
        let mut keys = Vec::new();
        for size in [12.0_f32, 16.0, 24.0] {
            let mut p = params("hello");
            p.font_id = 7;
            p.font_bytes = &font_bytes;
            p.font_size_px = size;
            keys.push(shaper.variation_key(&p));
        }
        assert_eq!(keys[0], keys[1]);
        assert_eq!(keys[1], keys[2]);
    }

    #[test]
    fn release_scratch_clears_cached_fonts() {
        let font_bytes = real_font_bytes("NotoSans.ttf");
        let mut shaper = Shaper::new();
        let mut p = params("hello");
        p.font_id = 7;
        p.font_bytes = &font_bytes;
        p.font_size_px = 16.0;
        shape_one(&mut shaper, p);
        assert!(!shaper.font_cache.is_empty() && !shaper.base_font_cache.is_empty());
        shaper.release_scratch();
        assert!(shaper.font_cache.is_empty());
        assert!(shaper.base_font_cache.is_empty());
    }

    #[test]
    fn shared_font_blob_is_not_copied_per_face() {
        let mut font_bytes = real_font_bytes("Arimo.ttf");
        font_bytes.resize(8 * 1024 * 1024, 0);
        let blob = Blob::from(font_bytes);
        let mut shaper = Shaper::new();
        let base_strong = blob.strong_count();
        for face in 0..16u32 {
            let mut p = params("abc");
            p.font_id = 100 + face;
            p.font_size_px = 16.0;
            p.font_bytes = blob.data();
            p.font_blob = Some(&blob);
            let out = shape_one(&mut shaper, p);
            assert_eq!(out.glyphs.len(), 3);
            assert!(out.total_advance() > 0.0);
        }
        assert_eq!(shaper.base_font_cache.len(), 16);
        assert!(shaper
            .base_font_cache
            .values()
            .all(|entry| entry.font.is_some()));
        assert!(blob.strong_count() >= base_strong + 16);
    }

    #[test]
    fn resolved_weight_clamps_variable_axis_and_shaping() {
        let bytes = real_font_bytes("InterVariable.ttf");
        let mut registry = FontRegistry::new();
        registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("Inter".into()),
                    weight_min: Some(600.0),
                    weight_max: Some(900.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("variable font registers");
        let resolved = registry
            .resolve_detailed(
                &["Inter"],
                GenericFamily::SansSerif,
                400.0,
                FontStyle::Normal,
                100.0,
                Some('a'),
            )
            .expect("font resolves");
        assert_eq!(resolved.weight, 600.0);
        let (blob, face_index) = registry.font_blob(resolved.id).expect("font blob");
        let mut clamped = params("Hamburgefonstiv");
        clamped.font_id = resolved.id.index() + 1;
        clamped.font_bytes = blob.data();
        clamped.face_index = face_index;
        clamped.font_size_px = 16.0;
        clamped.options.weight = resolved.weight;
        let mut shaper = Shaper::new();
        let clamped_out = shape_one(&mut shaper, clamped);
        let mut explicit = clamped;
        explicit.options.weight = 600.0;
        let explicit_out = shape_one(&mut shaper, explicit);
        let mut unclamped = clamped;
        unclamped.options.weight = 400.0;
        let unclamped_out = shape_one(&mut shaper, unclamped);
        assert_eq!(clamped_out, explicit_out);
        assert_ne!(clamped_out.total_advance(), unclamped_out.total_advance());
    }

    #[test]
    fn variable_font_weight_changes_shaping_and_cache_key() {
        let font_bytes = real_font_bytes("InterVariable.ttf");
        let mut shaper = Shaper::new();
        let mut regular_params = params("Hamburgefonstiv");
        regular_params.font_id = 11;
        regular_params.font_bytes = &font_bytes;
        regular_params.font_size_px = 16.0;
        let regular = shape_one(&mut shaper, regular_params);
        let mut bold_params = regular_params;
        bold_params.options.weight = 800.0;
        let bold = shape_one(&mut shaper, bold_params);
        assert_ne!(regular.total_advance(), bold.total_advance());
        assert_ne!(
            shaper.cache_key_for(&regular_params),
            shaper.cache_key_for(&bold_params)
        );
    }

    #[test]
    fn small_caps_and_extra_features_shape_and_cache_apart() {
        let font_bytes = real_font_bytes("NotoSans.ttf");
        let mut p = params("abc");
        p.font_id = 7;
        p.font_bytes = &font_bytes;
        p.font_size_px = 16.0;
        let smcp = ShapeFeatures {
            small_caps: true,
            ..ShapeFeatures::default()
        };
        let base_features = shape_features(&p, &ShapeFeatures::default());
        let small_caps_features = shape_features(&p, &smcp);
        assert!(base_features
            .iter()
            .all(|feature| feature.tag != harfrust::Tag::new(b"smcp")));
        assert!(small_caps_features
            .iter()
            .any(|feature| feature.tag == harfrust::Tag::new(b"smcp") && feature.value == 1));
        let mut shaper = Shaper::new();
        let base = shape_one(&mut shaper, p);
        let mut out = ShapedBuffer::default();
        shaper.shape_run_with_features(p, &smcp, &mut out);
        assert_ne!(base, out);
        assert_ne!(
            shaper.cache_key_for(&p),
            shaper.cache_key_for_features(&p, &smcp)
        );

        let mut liga_params = params("fi");
        liga_params.font_id = 7;
        liga_params.font_bytes = &font_bytes;
        liga_params.font_size_px = 16.0;
        let ligated = shape_one(&mut shaper, liga_params);
        let disable_liga = ShapeFeatures {
            extra_features: vec![(*b"liga", 0)].into_boxed_slice(),
            ..ShapeFeatures::default()
        };
        let mut unligated = ShapedBuffer::default();
        shaper.shape_run_with_features(liga_params, &disable_liga, &mut unligated);
        assert_eq!(unligated.glyphs.len(), 2);
        assert!(ligated.glyphs.len() < unligated.glyphs.len());
        assert!(shape_features(&liga_params, &disable_liga)
            .iter()
            .any(|feature| feature.tag == harfrust::Tag::new(b"liga") && feature.value == 0));
        assert_ne!(
            shaper.cache_key_for(&liga_params),
            shaper.cache_key_for_features(&liga_params, &disable_liga)
        );
    }

    #[test]
    fn language_is_applied_to_buffer_and_plan_cache() {
        let font_bytes = real_font_bytes("Arimo.ttf");
        let mut p = params("i");
        p.font_id = 7;
        p.font_bytes = &font_bytes;
        p.font_size_px = 16.0;
        let turkish = ShapeFeatures {
            language: Some("tr".into()),
            ..ShapeFeatures::default()
        };
        let mut shaper = Shaper::new();
        let mut out = ShapedBuffer::default();
        shaper.shape_run_with_features(p, &turkish, &mut out);
        assert!(shaper
            .plan_cache
            .values()
            .any(|plan| { plan.language().map(|language| language.as_str()) == Some("tr") }));
        assert_ne!(features_key(&turkish), 0);
        assert_ne!(
            shaper.cache_key_for(&p),
            shaper.cache_key_for_features(&p, &turkish)
        );
    }

    #[test]
    fn emoji_presentation_follows_vs16_and_emoji_sequences() {
        use super::emoji_presentation_for_text;
        for text in [
            "🔍\u{FE0F}",
            "1\u{FE0F}\u{20E3}",
            "1\u{20E3}",
            "\u{1F1FA}\u{1F1F8}",
            "👨\u{200D}👩\u{200D}👧",
            "👍\u{1F3FD}",
        ] {
            assert!(emoji_presentation_for_text(text), "{text:?}");
        }
        for text in [
            "🔍",
            "©",
            "☺",
            "❤",
            "👍",
            "🔍\u{FE0E}",
            "👍\u{1F3FD}\u{FE0E}",
            "क\u{200D}ष",
        ] {
            assert!(!emoji_presentation_for_text(text), "{text:?}");
        }
    }

    #[test]
    fn byte_offset_at_x_snaps_to_grapheme_and_cluster_edges() {
        let mut shaper = Shaper::new();
        let ltr = shape_one(&mut shaper, params("ab"));
        assert_eq!(byte_offset_at_x(&ltr.glyphs, "ab", 0.0, false), 0);
        assert_eq!(byte_offset_at_x(&ltr.glyphs, "ab", 4.0, false), 1);
        assert_eq!(byte_offset_at_x(&ltr.glyphs, "ab", 100.0, false), 2);
        let mut rtl_params = params("ab");
        rtl_params.is_rtl = true;
        let rtl = shape_one(&mut shaper, rtl_params);
        assert_eq!(byte_offset_at_x(&rtl.glyphs, "ab", 0.0, true), 2);
        assert_eq!(byte_offset_at_x(&rtl.glyphs, "ab", 6.0, true), 1);
        assert_eq!(byte_offset_at_x(&rtl.glyphs, "ab", 12.0, true), 0);

        let combining = [
            ShapedGlyph {
                glyph_id: 1,
                cluster: 0,
                x_advance: 10.0,
                ..ShapedGlyph::default()
            },
            ShapedGlyph {
                glyph_id: 2,
                cluster: 1,
                x_advance: 0.0,
                ..ShapedGlyph::default()
            },
            ShapedGlyph {
                glyph_id: 3,
                cluster: 3,
                x_advance: 10.0,
                ..ShapedGlyph::default()
            },
        ];
        assert_eq!(byte_offset_at_x(&combining, "a\u{301}b", 6.0, false), 3);
        assert_eq!(byte_offset_at_x(&combining, "a\u{301}b", 2.0, false), 0);
        let ligature = [
            ShapedGlyph {
                glyph_id: 1,
                cluster: 0,
                x_advance: 12.0,
                ..ShapedGlyph::default()
            },
            ShapedGlyph {
                glyph_id: 2,
                cluster: 2,
                x_advance: 10.0,
                ..ShapedGlyph::default()
            },
        ];
        assert_eq!(byte_offset_at_x(&ligature, "fii", 8.0, false), 2);
        assert_eq!(byte_offset_at_x(&ligature, "fii", 3.0, false), 0);
        assert_eq!(byte_offset_at_x(&[], "abc", 5.0, false), 0);
        assert_eq!(byte_offset_at_x(&[], "abc", 5.0, true), 3);
    }

    fn compare_shaped(got: &ShapedBuffer, want: &ShapedBuffer) {
        assert_eq!(got.glyphs.len(), want.glyphs.len());
        for (got, want) in got.glyphs.iter().zip(&want.glyphs) {
            assert_eq!(got.glyph_id, want.glyph_id);
            assert_eq!(got.cluster, want.cluster);
            assert_eq!(got.flags, want.flags);
            assert_eq!(got.x_advance.to_bits(), want.x_advance.to_bits());
            assert_eq!(got.y_advance.to_bits(), want.y_advance.to_bits());
            assert_eq!(got.x_offset.to_bits(), want.x_offset.to_bits());
            assert_eq!(got.y_offset.to_bits(), want.y_offset.to_bits());
        }
        assert_eq!(got.runs.len(), want.runs.len());
        for (got, want) in got.runs.iter().zip(&want.runs) {
            assert_eq!(got.advance.to_bits(), want.advance.to_bits());
            assert_eq!(got.glyph_len, want.glyph_len);
            assert_eq!(got.source_start, want.source_start);
        }
    }

    #[test]
    fn cached_glyphs_match_fresh_shaping_bit_for_bit() {
        let cases = [
            ("NotoSans.ttf", "AV", false, 0.0, 0u32),
            ("NotoSans.ttf", "office", false, 0.0, 0),
            ("NotoSans.ttf", "e\u{0301}", false, 0.0, 0),
            ("NotoSans.ttf", "n\u{0303}", false, 0.0, 3),
            ("NotoSansArabic.ttf", "العربية", false, 0.0, 0),
            (
                "NotoSansCJKjp-Regular.shaping.otf",
                "漢字テスト",
                false,
                0.0,
                0,
            ),
            ("noto-color-emoji.shaping.otf", "😀", false, 0.0, 0),
            ("NotoSansCJKjp-Regular.shaping.otf", "漢字", true, 0.0, 0),
            ("NotoSans.ttf", "abc", false, 1.5, 0),
        ];
        for (index, (font, text, is_vertical, letter_spacing, source_offset)) in
            cases.into_iter().enumerate()
        {
            let bytes = real_font_bytes(font);
            let mut fresh = Shaper::with_cache_cap(0);
            let mut warm = Shaper::new();
            let make = |shaper: &mut Shaper| {
                let mut p = params(text);
                p.font_id = u32::try_from(index).unwrap_or(0) + 1;
                p.font_bytes = &bytes;
                p.font_size_px = 16.0;
                p.is_vertical = is_vertical;
                p.letter_spacing = letter_spacing;
                p.source_offset = source_offset;
                shape_one(shaper, p)
            };
            let want = make(&mut fresh);
            compare_shaped(&make(&mut warm), &want);
            compare_shaped(&make(&mut warm), &want);
            if letter_spacing == 0.0 {
                assert!(warm.cache_hits() > 0, "{font} {text}");
            }
        }
    }

    #[test]
    fn latin_words_are_stored_compact_and_vertical_ones_at_full_size() {
        let latin = real_font_bytes("NotoSans.ttf");
        let mut shaper = Shaper::new();
        shaper.ascii_disabled = true;
        let mut p = params("AV");
        p.font_id = 7;
        p.font_bytes = &latin;
        p.font_size_px = 16.0;
        shape_one(&mut shaper, p);
        assert!(shaper.cache.full_glyphs.is_empty());
        assert!(!shaper.cache.glyph_buf.is_empty());
        let cjk = real_font_bytes("NotoSansCJKjp-Regular.shaping.otf");
        let mut p = params("漢字");
        p.font_id = 8;
        p.font_bytes = &cjk;
        p.font_size_px = 16.0;
        p.is_vertical = true;
        shape_one(&mut shaper, p);
        assert!(!shaper.cache.full_glyphs.is_empty());
    }

    #[test]
    fn compact_and_full_size_glyphs_round_trip_bits() {
        let neg_zero = f32::from_bits(0x8000_0000);
        let mut cache = WordShapeCache::new(4);
        let p = params("ab");
        let compact = [
            ShapedGlyph {
                glyph_id: 36,
                cluster: 0,
                x_advance: 0.29296875,
                y_advance: 0.0,
                x_offset: 0.0,
                y_offset: neg_zero,
                flags: 1,
            },
            ShapedGlyph {
                glyph_id: 37,
                cluster: 1,
                x_advance: 0.5,
                y_advance: 0.0,
                x_offset: 0.0,
                y_offset: neg_zero,
                flags: 0,
            },
        ];
        cache.insert(1, &p, &compact, 0.8, 0);
        let entry = cache.lookup(1, &p, 0).expect("compact entry");
        assert!(!entry.is_full());
        let mut out = ShapedBuffer::default();
        let advance = cache.append_cached(entry, &mut out, p);
        assert_eq!(out.glyphs.len(), 2);
        for (got, want) in out.glyphs.iter().zip(&compact) {
            assert_eq!(got.glyph_id, want.glyph_id);
            assert_eq!(got.cluster, want.cluster);
            assert_eq!(got.flags, want.flags);
            assert_eq!(got.x_advance.to_bits(), (want.x_advance * 10.0).to_bits());
            assert_eq!(got.y_advance.to_bits(), (want.y_advance * 10.0).to_bits());
            assert_eq!(got.x_offset.to_bits(), (want.x_offset * 10.0).to_bits());
            assert_eq!(got.y_offset.to_bits(), (want.y_offset * 10.0).to_bits());
        }
        let expected = out.glyphs[0].x_advance + out.glyphs[1].x_advance;
        assert_eq!(advance.to_bits(), expected.to_bits());
        let trailing = cache.trailing_advance(entry, 1, false);
        assert_eq!(trailing.to_bits(), compact[1].x_advance.to_bits());

        let wide = [
            ShapedGlyph {
                glyph_id: 70_000,
                cluster: 0,
                x_advance: 600.0,
                y_advance: 0.0,
                x_offset: 0.0,
                y_offset: neg_zero,
                flags: 0,
            },
            ShapedGlyph {
                glyph_id: 5,
                cluster: 256,
                x_advance: 300.0,
                ..ShapedGlyph::default()
            },
        ];
        let p = params("wide");
        cache.insert(2, &p, &wide, 900.0, 0);
        let entry = cache.lookup(2, &p, 0).expect("full entry");
        assert!(entry.is_full());
        let mut out = ShapedBuffer::default();
        cache.append_cached(entry, &mut out, p);
        assert_eq!(out.glyphs.len(), 2);
        for (got, want) in out.glyphs.iter().zip(&wide) {
            assert_eq!(got.glyph_id, want.glyph_id);
            assert_eq!(got.cluster, want.cluster);
            assert_eq!(got.x_advance.to_bits(), (want.x_advance * 10.0).to_bits());
            assert_eq!(got.y_advance.to_bits(), (want.y_advance * 10.0).to_bits());
            assert_eq!(got.x_offset.to_bits(), (want.x_offset * 10.0).to_bits());
            assert_eq!(got.y_offset.to_bits(), (want.y_offset * 10.0).to_bits());
        }
    }

    #[test]
    fn word_cache_glyph_pool_stays_bounded() {
        let neg_zero = f32::from_bits(0x8000_0000);
        let mut cache = WordShapeCache::new(1);
        let glyphs: Vec<ShapedGlyph> = (0..16)
            .map(|cluster| ShapedGlyph {
                glyph_id: 36,
                cluster,
                x_advance: 0.5,
                y_advance: 0.0,
                x_offset: 0.0,
                y_offset: neg_zero,
                flags: 0,
            })
            .collect();
        let p = params("ab");
        for key in 0..100u64 {
            cache.insert(key, &p, &glyphs, 4.0, 0);
        }
        assert!(cache.entries.len() <= 1);
        assert!(cache.glyph_buf.len() <= 1024);
        assert!(cache.full_glyphs.is_empty());
        assert!(cache.word_buf.len() <= 1024);
        assert!(cache.lookup(99, &p, 0).is_some());
    }

    fn assert_buffer_bit_equal(got: &ShapedBuffer, expected: &ShapedBuffer, context: &str) {
        assert_eq!(got.glyphs.len(), expected.glyphs.len(), "{context}");
        assert_eq!(got.runs.len(), expected.runs.len(), "{context}");
        for (g, e) in got.glyphs.iter().zip(&expected.glyphs) {
            assert_eq!(g.glyph_id, e.glyph_id, "{context}");
            assert_eq!(g.cluster, e.cluster, "{context}");
            assert_eq!(g.flags, e.flags, "{context}");
            assert_eq!(g.x_advance.to_bits(), e.x_advance.to_bits(), "{context}");
            assert_eq!(g.y_advance.to_bits(), e.y_advance.to_bits(), "{context}");
            assert_eq!(g.x_offset.to_bits(), e.x_offset.to_bits(), "{context}");
            assert_eq!(g.y_offset.to_bits(), e.y_offset.to_bits(), "{context}");
        }
        for (r, e) in got.runs.iter().zip(&expected.runs) {
            assert_eq!(r.glyph_start, e.glyph_start, "{context}");
            assert_eq!(r.glyph_len, e.glyph_len, "{context}");
            assert_eq!(r.source_start, e.source_start, "{context}");
            assert_eq!(r.source_end, e.source_end, "{context}");
            assert_eq!(r.advance.to_bits(), e.advance.to_bits(), "{context}");
            assert_eq!(
                (r.font_id, r.is_rtl, r.is_vertical),
                (e.font_id, e.is_rtl, e.is_vertical),
                "{context}"
            );
        }
    }

    #[test]
    fn ascii_fast_path_matches_harfrust_across_bundled_fonts() {
        let fonts = [
            "Arimo.ttf",
            "NotoSans.ttf",
            "NotoSerif.ttf",
            "Gelasio.ttf",
            "InterVariable.ttf",
        ];
        let texts = [
            "AV",
            "To",
            "Wa",
            "hello",
            "fi",
            "fl",
            "office",
            "The quick brown fox",
            "0.5/2",
            "a b",
        ];
        for name in fonts {
            let bytes = real_font_bytes(name);
            for (size, letter, word) in [(16.0_f32, 0.0_f32, 0.0_f32), (23.5, 0.5, 1.25)] {
                for text in texts {
                    let mut p = params(text);
                    p.font_id = 7;
                    p.font_bytes = &bytes;
                    p.font_size_px = size;
                    p.letter_spacing = letter;
                    p.word_spacing = word;
                    let mut reference = Shaper::new();
                    reference.ascii_disabled = true;
                    let expected = shape_one(&mut reference, p);
                    let mut fast = Shaper::new();
                    let got = shape_one(&mut fast, p);
                    assert_buffer_bit_equal(
                        &got,
                        &expected,
                        &format!("{name} {text:?} size={size} spacing=({letter},{word})"),
                    );
                }
            }
        }
    }

    #[test]
    fn ascii_fast_path_kerning_ligatures_and_laziness() {
        let bytes = real_font_bytes("NotoSans.ttf");
        let mut shaper = Shaper::new();
        let mut p = params("A");
        p.font_id = 7;
        p.font_bytes = &bytes;
        p.font_size_px = 16.0;
        let single = shape_one(&mut shaper, p);
        assert_eq!(single.glyphs.len(), 1);
        assert_eq!(shaper.ascii_hits, 1);
        let table = shaper
            .ascii_tables
            .iter()
            .find_map(|slot| slot.table.as_ref())
            .expect("ASCII table");
        assert!(table.kern_allocated());
        assert_eq!(table.pair(b'f', b'i'), crate::ascii_shape::PAIR_SLOW);
        let av = table.pair(b'A', b'V');
        assert_ne!(av, crate::ascii_shape::PAIR_NEW);
        assert_ne!(av, crate::ascii_shape::PAIR_SLOW);
        assert_ne!(av, 0);
        let mut pair = p;
        pair.text = "AV";
        let kerned = shape_one(&mut shaper, pair);
        assert_eq!(shaper.ascii_hits, 2);
        assert!(shaper
            .ascii_tables
            .iter()
            .any(|slot| slot.table.as_ref().is_some_and(|t| t.kern_allocated())));
        let mut reference = Shaper::new();
        reference.ascii_disabled = true;
        let expected = shape_one(&mut reference, pair);
        assert_buffer_bit_equal(&kerned, &expected, "AV");
        let mut unkerned = pair;
        unkerned.options.kerning = false;
        let without = shape_one(&mut reference, unkerned);
        assert!(kerned.total_advance() < without.total_advance());

        for (text, limit) in [("fi", 2), ("fl", 2), ("office", 6)] {
            let mut lig = p;
            lig.text = text;
            let hits = shaper.ascii_hits;
            let got = shape_one(&mut shaper, lig);
            assert_eq!(shaper.ascii_hits, hits, "{text} must fall back");
            assert!(got.glyphs.len() < limit, "{text} should ligate");
            let want = shape_one(&mut reference, lig);
            assert_buffer_bit_equal(&got, &want, text);
        }

        for (rtl, vertical) in [(true, false), (false, true)] {
            let mut axes = pair;
            axes.is_rtl = rtl;
            axes.is_vertical = vertical;
            let hits = shaper.ascii_hits;
            let got = shape_one(&mut shaper, axes);
            assert_eq!(shaper.ascii_hits, hits);
            let want = shape_one(&mut reference, axes);
            assert_buffer_bit_equal(&got, &want, "axes");
        }
    }

    #[test]
    fn ascii_parity_for_noto_faces() {
        use crate::ascii_shape::AsciiTable;
        let fonts = [
            "NotoSans.ttf",
            "NotoSans-Italic.ttf",
            "NotoSerif.ttf",
            "NotoSansMono.ttf",
        ];
        let fast_text = "of for from function reference default AV To Wa";
        let ligature_text = "fi fl office";
        let texts = [
            fast_text,
            ligature_text,
            "AV To Wa",
            "hello world",
            "0.5/2",
            "The quick brown fox jumps over the lazy dog",
        ];
        for name in fonts {
            let bytes = real_font_bytes(name);
            let font = Font::new(bytes.clone(), 0).expect("font parses");
            assert!(
                AsciiTable::build(&font, &bytes, 0).is_some(),
                "{name} has an ASCII table"
            );
            let mut fast = Shaper::new();
            let mut reference = Shaper::new();
            reference.ascii_disabled = true;
            for text in texts {
                let mut p = params(text);
                p.font_id = 7;
                p.font_bytes = &bytes;
                p.font_size_px = 16.0;
                let before = fast.ascii_hits;
                let got = shape_one(&mut fast, p);
                let expected = shape_one(&mut reference, p);
                assert_buffer_bit_equal(&got, &expected, &format!("{name} {text:?}"));
                if text == fast_text {
                    assert!(fast.ascii_hits > before, "{name} uses the fast path");
                }
                if text == ligature_text {
                    if expected.glyphs.len() < text.len() {
                        assert_eq!(fast.ascii_hits, before, "{name} falls back on ligatures");
                    } else {
                        assert!(fast.ascii_hits > before, "{name} fast paths plain text");
                    }
                }
            }
        }
    }

    #[test]
    fn ascii_measure_matches_reference_bit_for_bit() {
        let bytes = real_font_bytes("NotoSans.ttf");
        let cases = [
            ("hello", 0.0, 0.0, 0, 5, false),
            ("hello world", 0.0, 0.0, 0, 5, false),
            ("hello world", 0.0, 0.0, 7, 11, true),
            ("a b", 0.5, 1.25, 3, 2, false),
            ("abc", 1.5, 0.0, 0, 3, true),
            ("The quick brown fox", 1.5, 2.0, 40, 10, false),
            ("AV", 0.0, 0.0, 0, 0, false),
        ];
        for (text, letter, word, offset, trim, single) in cases {
            let mut p = params(text);
            p.font_id = 7;
            p.font_bytes = &bytes;
            p.font_size_px = 23.5;
            p.source_offset = offset;
            p.letter_spacing = letter;
            p.word_spacing = word;
            let mut fast = Shaper::new();
            let mut reference = Shaper::new();
            reference.ascii_disabled = true;
            let mut scratch = ShapedBuffer::default();
            let got = fast.measure_run_advance_split(p, trim, single, &mut scratch);
            let want = reference.measure_run_advance_split(p, trim, single, &mut scratch);
            assert_eq!(got.0.to_bits(), want.0.to_bits(), "{text} total");
            assert_eq!(got.1.to_bits(), want.1.to_bits(), "{text} trailing");
        }
    }

    #[test]
    fn ascii_table_is_lazy_for_non_ascii_runs() {
        let bytes = real_font_bytes("NotoSans.ttf");
        let mut shaper = Shaper::new();
        let mut p = params("caf\u{e9}");
        p.font_id = 7;
        p.font_bytes = &bytes;
        p.font_size_px = 16.0;
        let out = shape_one(&mut shaper, p);
        assert_eq!(out.glyphs.len(), 4);
        assert!(shaper.ascii_tables.is_empty());
        p.text = "AV";
        let _ = shape_one(&mut shaper, p);
        assert!(!shaper.ascii_tables.is_empty());
        shaper.release_scratch();
        assert!(shaper.ascii_tables.is_empty());
    }
}
