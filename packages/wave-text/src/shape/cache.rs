//! Cache keys, compact glyph storage and the bounded word-shape cache.

use std::mem::size_of;

use crate::ascii_shape::{ASCII_MAX, ASCII_MIN, AsciiKey, AsciiTable};
use crate::set_assoc_cache::SetAssocCache;

use super::run::{CapsMode, ShapeFeatures, ShapeRunParams, ShapedBuffer, ShapedGlyph, primary_advance};
use super::{CACHEABLE_WORD_MAX_BYTES, Shaper, WORD_KEY_MIX, contains_whitespace, features_key};

pub(super) type WordShapeKey = u64;
pub(super) type FontKey = (u32, u32, u32, u64);
pub(super) type PlanKey = (u32, u32, u32, u8, Option<u32>, u8, u64, u64);
pub(super) type BaseAxes = ((u32, u32, u32), bool, bool, bool);

/// One per-face ASCII table slot, keyed by font identity and variation.
pub(super) struct AsciiSlot {
    pub(super) key: AsciiKey,
    pub(super) table: Option<AsciiTable>,
}

/// The inputs and result of the last ASCII table lookup: the face, its variation inputs, and
/// the table slot they resolved to.
#[derive(Clone, Copy)]
pub(super) struct AsciiHot {
    pub(super) font_id: u32,
    pub(super) font_generation: u32,
    pub(super) face_index: u32,
    pub(super) weight_bits: u32,
    pub(super) size_bits: u32,
    pub(super) optical_size: bool,
    pub(super) key: AsciiKey,
    pub(super) units: u16,
    pub(super) slot: usize,
}

impl AsciiHot {
    #[inline]
    pub(super) fn matches(&self, params: &ShapeRunParams<'_>) -> bool {
        self.font_id == params.font_id
            && self.font_generation == params.font_generation
            && self.face_index == params.face_index
            && self.weight_bits == params.options.weight.to_bits()
            && self.size_bits == params.font_size_px.to_bits()
            && self.optical_size == params.options.optical_size
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PairKey {
    pub(super) font_id: u32,
    pub(super) font_generation: u32,
    pub(super) first: char,
    pub(super) second: char,
    pub(super) variation: u64,
    pub(super) flags: u8,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct WordShapeEntry {
    variation_key: u64,
    features_key: u64,
    word_start: u32,
    glyph_start: u32,
    font_id: u32,
    font_generation: u32,
    pub(super) advance: f32,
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
    pub(super) fn is_full(self) -> bool {
        (self.packed >> 24) & u32::from(FLAG_FULL_GLYPHS) != 0
    }
}

#[inline]
pub(super) fn has_font_data(params: &ShapeRunParams<'_>) -> bool {
    !params.font_bytes.is_empty() || params.font_blob.is_some()
}

/// Whether `features` equals `ShapeFeatures::default()`, without building one to compare.
#[inline]
pub(super) fn features_are_default(features: &ShapeFeatures) -> bool {
    features.caps == CapsMode::Normal
        && !features.small_caps
        && !features.unicase_small_caps
        && !features.synthetic_caps
        && features.extra_features.is_empty()
        && features.language.is_none()
}

/// Whether every byte is printable ASCII (`0x20..=0x7E`), eight bytes at a time.
#[inline]
pub(super) fn ascii_printable(bytes: &[u8]) -> bool {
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
pub(super) fn word_shape_flags(params: &ShapeRunParams<'_>) -> u8 {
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
pub(super) struct CompactGlyph {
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
pub(super) fn reserve_glyphs(glyphs: &mut Vec<ShapedGlyph>, extra: usize) {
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
pub(super) struct WordShapeCache {
    pub(super) entries: SetAssocCache<WordShapeEntry>,
    pub(super) word_buf: String,
    pub(super) glyph_buf: Vec<CompactGlyph>,
    pub(super) full_glyphs: Vec<ShapedGlyph>,
    /// Keys inserted since the last compaction, used to find the live entries.
    keys: Vec<u64>,
    #[cfg(test)]
    pub(super) compactions: usize,
    pub(super) max_entries: usize,
    pub(super) hits: u64,
    pub(super) misses: u64,
}

impl WordShapeCache {
    pub(super) fn new(max_entries: usize) -> Self {
        Self {
            entries: SetAssocCache::new(max_entries),
            word_buf: String::new(),
            glyph_buf: Vec::new(),
            full_glyphs: Vec::new(),
            keys: Vec::new(),
            #[cfg(test)]
            compactions: 0,
            max_entries,
            hits: 0,
            misses: 0,
        }
    }

    /// Append the word's glyphs to `out`, scaled and shifted by the run offset. Cached sizes
    /// are positive, so a compact glyph's zero fields keep their bits without scaling.
    pub(super) fn append_cached(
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
    pub(super) fn trailing_advance(
        &self,
        entry: WordShapeEntry,
        trim_local: usize,
        is_vertical: bool,
    ) -> f32 {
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
    pub(super) fn lookup(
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

    /// Free the bytes of entries that left the cache. Live ones stay up to half of the caps:
    /// a cache left nearly full would be copied again at each of the next inserts.
    fn compact(
        &mut self,
        word_cap: usize,
        glyph_cap: usize,
        word_extra: usize,
        glyph_extra: usize,
    ) {
        #[cfg(test)]
        {
            self.compactions += 1;
        }
        let word_limit = word_cap.saturating_sub(word_extra).min(word_cap / 2);
        let glyph_limit = glyph_cap.saturating_sub(glyph_extra).min(glyph_cap / 2);
        let mut keys = std::mem::take(&mut self.keys);
        keys.sort_unstable();
        keys.dedup();
        let mut live = Vec::with_capacity(keys.len().min(self.max_entries));
        for key in keys {
            if let Some(entry) = self.entries.get(key, |_| true) {
                live.push((key, entry));
            }
        }
        let old_word = std::mem::take(&mut self.word_buf);
        let old_glyph = std::mem::take(&mut self.glyph_buf);
        let old_full = std::mem::take(&mut self.full_glyphs);
        self.entries.clear();
        for (key, mut entry) in live {
            let word_start = entry.word_start as usize;
            let word_end = word_start.saturating_add(entry.word_len());
            let Some(word) = old_word.get(word_start..word_end) else {
                continue;
            };
            if self.word_buf.len() + word.len() > word_limit {
                continue;
            }
            let glyph_start = entry.glyph_start as usize;
            let glyph_end = glyph_start.saturating_add(entry.glyph_len());
            if self.glyph_buf.len() + self.full_glyphs.len() + entry.glyph_len() > glyph_limit {
                continue;
            }
            if entry.is_full() {
                let Some(slice) = old_full.get(glyph_start..glyph_end) else {
                    continue;
                };
                entry.glyph_start = u32::try_from(self.full_glyphs.len()).unwrap_or(u32::MAX);
                self.full_glyphs.extend_from_slice(slice);
            } else {
                let Some(slice) = old_glyph.get(glyph_start..glyph_end) else {
                    continue;
                };
                entry.glyph_start = u32::try_from(self.glyph_buf.len()).unwrap_or(u32::MAX);
                self.glyph_buf.extend_from_slice(slice);
            }
            entry.word_start = u32::try_from(self.word_buf.len()).unwrap_or(u32::MAX);
            self.word_buf.push_str(word);
            self.entries.insert(key, entry);
            self.keys.push(key);
        }
    }

    pub(super) fn insert(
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
            self.compact(word_cap, glyph_cap, word.len(), glyphs.len());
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
        self.keys.push(key);
    }

    /// Give back the room that nothing uses. A long page fills the cache several times, and after
    /// the last time most of it is empty.
    pub(super) fn release_spare(&mut self) {
        if self.glyph_buf.capacity() > self.glyph_buf.len() * 2 {
            self.glyph_buf.shrink_to_fit();
        }
        if self.full_glyphs.capacity() > self.full_glyphs.len() * 2 {
            self.full_glyphs.shrink_to_fit();
        }
        if self.word_buf.capacity() > self.word_buf.len() * 2 {
            self.word_buf.shrink_to_fit();
        }
        if self.keys.capacity() > self.keys.len() * 2 {
            self.keys.shrink_to_fit();
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.word_buf = String::new();
        self.glyph_buf = Vec::new();
        self.full_glyphs = Vec::new();
        self.keys = Vec::new();
        #[cfg(test)]
        {
            self.compactions = 0;
        }
    }
}

impl Shaper {
    #[inline]
    pub(super) fn cache_entry_params(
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
