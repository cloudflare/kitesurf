// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bit-exact ASCII advances for advance-only measurement, built from the shaper itself.

use rustc_hash::FxHashMap;
use wave_text::shape::{
    CapsMode, ShapeContext, ShapeFeatures, ShapeRunParams, ShapedBuffer, ShapedGlyph, Shaper,
};

const FIRST: u8 = 0x20;
const LAST: u8 = 0x7E;
const COUNT: usize = (LAST - FIRST + 1) as usize;
const PAIR_COUNT: usize = COUNT * COUNT;
const PAIR_WORDS: usize = PAIR_COUNT.div_ceil(64);
const MAX_LUTS: usize = 64;
const MAX_FACES: usize = 16;
const PROBE_ALPHABET: &str =
    " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";
const PROBE_TEXT: &str =
    "The quick brown fox jumps over the lazy dog 0123456789. Sphinx of black quartz, judge my vow!";
const PROBES: [(&str, bool); 4] = [
    (PROBE_ALPHABET, true),
    (PROBE_TEXT, true),
    ("ffi", false),
    ("ffl", false),
];

/// One printable ASCII character shaped alone, with its advance and offsets scaled to size.
#[derive(Clone, Copy, Debug)]
struct SingleGlyph {
    glyph_id: u32,
    x_advance: f32,
    y_advance: f32,
    x_offset: f32,
    y_offset: f32,
}

impl SingleGlyph {
    const ZERO: Self = Self {
        glyph_id: 0,
        x_advance: 0.0,
        y_advance: 0.0,
        x_offset: 0.0,
        y_offset: 0.0,
    };
}

/// Scaled advances of the printable ASCII characters for one font, size and shaping setup.
#[derive(Clone, Copy, Debug)]
struct AsciiAdvanceLut {
    advances: [f32; COUNT],
    glyphs: [SingleGlyph; COUNT],
}

const _: () = assert!(std::mem::size_of::<AsciiAdvanceLut>() == 2280);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LutKey {
    font_id: u32,
    face_index: u32,
    font_generation: u32,
    font_size_bits: u32,
    weight_bits: u32,
    optical_size: bool,
    kerning: bool,
    ligatures: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FaceKey {
    font_id: u32,
    face_index: u32,
    font_generation: u32,
    weight_bits: u32,
    optical_size: bool,
    kerning: bool,
    ligatures: bool,
}

/// Whether one face's table scaled from a unit size matches every size, once checked.
#[derive(Debug)]
enum UnitLut {
    Untried,
    Usable(Box<AsciiAdvanceLut>),
    Unusable,
}

/// Pair interaction verdicts and neutral neighbours, shared by every size of one face.
#[derive(Debug)]
struct FaceEntry {
    key: FaceKey,
    /// One bit per ordered pair already probed that shapes like its two singles.
    no_interact: [u64; PAIR_WORDS],
    /// One bit per ordered pair that shapes differently together than apart.
    interacts: [u64; PAIR_WORDS],
    /// Neutral neighbour before a character, 0 unknown, 0xff none found.
    neutral_before: [u8; COUNT],
    /// Neutral neighbour after a character, 0 unknown, 0xff none found.
    neutral_after: [u8; COUNT],
    /// Reusable buffer of the pair probe, so a probe allocates nothing.
    joined: ShapedBuffer,
    /// Table of one unit of font size, scaled to each size when it matches.
    unit: UnitLut,
    /// Unit advances of the two glyphs of each interacting pair, for every size to scale.
    unit_pairs: FxHashMap<u16, (f32, f32)>,
    /// Pair and size whose joined glyphs are in `joined`, so a kern build reuses them.
    joined_probe: Option<(u16, u32)>,
}

impl FaceEntry {
    fn new(key: FaceKey) -> Self {
        Self {
            key,
            no_interact: [0; PAIR_WORDS],
            interacts: [0; PAIR_WORDS],
            neutral_before: [0; COUNT],
            neutral_after: [0; COUNT],
            joined: ShapedBuffer::default(),
            unit: UnitLut::Untried,
            unit_pairs: FxHashMap::default(),
            joined_probe: None,
        }
    }

    /// Whether the pair shapes differently together than apart, probed once per face.
    #[cold]
    #[inline(never)]
    fn pair_interacts(
        &mut self,
        shaper: &mut Shaper,
        params: &ShapeRunParams<'_>,
        first: u8,
        second: u8,
        lut: &AsciiAdvanceLut,
    ) -> bool {
        let (word, mask) = pair_bit(first, second);
        if self.no_interact[word] & mask != 0 {
            return false;
        }
        if self.interacts[word] & mask != 0 {
            return true;
        }
        let interacts = self.shape_interacts(shaper, params, first, second, lut);
        if interacts {
            self.interacts[word] |= mask;
        } else {
            self.no_interact[word] |= mask;
        }
        interacts
    }

    /// Shape the pair joined and compare it with the table's singles, which match apart shaping.
    #[cold]
    #[inline(never)]
    fn shape_interacts(
        &mut self,
        shaper: &mut Shaper,
        params: &ShapeRunParams<'_>,
        first: u8,
        second: u8,
        lut: &AsciiAdvanceLut,
    ) -> bool {
        if first == b' ' || second == b' ' {
            let pair = [first, second];
            let Ok(text) = std::str::from_utf8(&pair) else {
                return true;
            };
            return shaper.graphemes_interact(*params, &text[..1], &text[1..]);
        }
        let features = ShapeFeatures::default();
        let joined_bytes = [first, second];
        let Ok(joined_text) = std::str::from_utf8(&joined_bytes) else {
            return true;
        };
        let joined_params = ShapeRunParams {
            text: joined_text,
            source_offset: 0,
            word_spacing: 1.0,
            ..*params
        };
        let pair = u16::from(first) << 8 | u16::from(second);
        self.joined_probe = Some((pair, params.font_size_px.to_bits()));
        let joined = &mut self.joined;
        joined.clear();
        shaper.shape_run_with_features(joined_params, &features, joined);
        for glyph in joined.glyphs.iter_mut() {
            glyph.flags = 0;
        }
        let [first_glyph, second_glyph] = joined.glyphs.as_slice() else {
            return true;
        };
        let first_single = &lut.glyphs[ascii_index(first)];
        let second_single = &lut.glyphs[ascii_index(second)];
        !(first_glyph.cluster == 0
            && second_glyph.cluster == 1
            && single_matches(first_glyph, first_single)
            && single_matches(second_glyph, second_single))
    }

    /// A printable non-space byte that shapes apart from a character on the given side.
    #[cold]
    #[inline(never)]
    fn neutral_neighbor(
        &mut self,
        shaper: &mut Shaper,
        params: &ShapeRunParams<'_>,
        ch: u8,
        before: bool,
        lut: &AsciiAdvanceLut,
    ) -> Option<u8> {
        let index = usize::from(ch - FIRST);
        let slot = if before {
            self.neutral_before[index]
        } else {
            self.neutral_after[index]
        };
        if slot == 0 {
            let mut found = u8::MAX;
            for candidate in FIRST..=LAST {
                if candidate == b' ' || candidate == ch {
                    continue;
                }
                let (left, right) = if before {
                    (candidate, ch)
                } else {
                    (ch, candidate)
                };
                if !self.pair_interacts(shaper, params, left, right, lut) {
                    found = candidate;
                    break;
                }
            }
            if before {
                self.neutral_before[index] = found;
            } else {
                self.neutral_after[index] = found;
            }
            return (found != u8::MAX).then_some(found);
        }
        (slot != u8::MAX).then_some(slot)
    }
}

/// Clamped index of a printable ASCII byte, so lookups need no bounds check.
#[inline]
fn ascii_index(byte: u8) -> usize {
    usize::from(byte.wrapping_sub(FIRST)).min(COUNT - 1)
}

/// Scaled advance of one printable ASCII byte from a LUT.
#[inline]
fn advance_at(lut: &AsciiAdvanceLut, byte: u8) -> f32 {
    lut.advances[ascii_index(byte)]
}

/// Word and mask of the bit that records one ordered pair of printable ASCII bytes.
#[inline]
fn pair_bit(first: u8, second: u8) -> (usize, u64) {
    let bit = ascii_index(first) * COUNT + ascii_index(second);
    (bit >> 6, 1u64 << (bit & 63))
}

/// Whether a shaped glyph equals one cached single glyph, ignoring flags and clusters.
fn single_matches(glyph: &ShapedGlyph, single: &SingleGlyph) -> bool {
    glyph.glyph_id == single.glyph_id
        && glyph.x_advance.to_bits() == single.x_advance.to_bits()
        && glyph.y_advance.to_bits() == single.y_advance.to_bits()
        && glyph.x_offset.to_bits() == single.x_offset.to_bits()
        && glyph.y_offset.to_bits() == single.y_offset.to_bits()
}

/// Exact scaled advances of one interacting pair, from shaping the pair alone.
#[derive(Clone, Copy, Debug)]
struct PairKern {
    /// Scaled advance of the first glyph when followed by the second.
    first: f32,
    /// Scaled advance of the second glyph when preceded by the first.
    second: f32,
    /// Bit 0: first differs from its single-character advance; bit 1: second does.
    flags: u8,
}

/// Cold pair state of one size, boxed so entry scans touch only the hot header.
#[derive(Debug)]
struct AsciiEntryState {
    /// One bit per interacting pair resolved with no advance effect at this size.
    verified: [u64; PAIR_WORDS],
    /// One bit per interacting pair accepted as a kerning pair at this size.
    kerned: [u64; PAIR_WORDS],
    /// Interacting pairs resolved once: additive kerning, or None to leave them to shaping.
    pairs: FxHashMap<u16, Option<PairKern>>,
}

#[derive(Debug)]
struct AsciiEntry {
    key: LutKey,
    face: usize,
    /// None when the font is not additive over ASCII, so later runs skip the probes.
    lut: Option<Box<AsciiAdvanceLut>>,
    /// Pair state of this size, built once with the entry.
    state: Box<AsciiEntryState>,
}

/// ASCII advance tables of one layout pass, invalidated when the font registry changes.
#[derive(Debug, Default)]
pub(super) struct AsciiLuts {
    generation: u32,
    entries: Vec<AsciiEntry>,
    faces: Vec<FaceEntry>,
}

type ResetFn = fn(&mut AsciiLuts, u32);
type InsertFaceFn = fn(&mut AsciiLuts, FaceKey) -> usize;
type InsertEntryFn = fn(
    &mut AsciiLuts,
    &mut Shaper,
    &ShapeRunParams<'_>,
    &ShapeFeatures,
    usize,
    LutKey,
    &mut ShapedBuffer,
) -> usize;
type VerifyBatchFn = fn(
    &mut Shaper,
    &ShapeRunParams<'_>,
    &ShapeFeatures,
    &AsciiAdvanceLut,
    &mut FaceEntry,
    &[u8],
    &mut ShapedBuffer,
) -> bool;
type ResolvePairsFn = fn(
    &mut Shaper,
    &ShapeRunParams<'_>,
    &ShapeFeatures,
    &mut FaceEntry,
    &mut AsciiEntry,
    &[u8],
    usize,
    bool,
    &mut ShapedBuffer,
) -> Option<(f32, f32, f32, f32, f32)>;

impl AsciiLuts {
    /// Measure a run as `(width, trailing, first, last, widest)` when it is additive ASCII.
    pub(super) fn measure(
        &mut self,
        shaper: &mut Shaper,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim: usize,
        context: ShapeContext<'_>,
        clusters: bool,
        scratch: &mut ShapedBuffer,
    ) -> Option<(f32, f32, f32, f32, f32)> {
        if !usable(params, features, context) {
            return None;
        }
        let bytes = params.text.as_bytes();
        if self.generation != params.font_generation {
            let reset: ResetFn = Self::reset;
            std::hint::black_box(reset)(self, params.font_generation);
        }
        let face_key = face_key_of(params);
        let face_index = match self.faces.iter().position(|face| face.key == face_key) {
            Some(index) => index,
            None => {
                let insert: InsertFaceFn = Self::insert_face;
                std::hint::black_box(insert)(self, face_key)
            }
        };
        let key = key_of(params);
        let index = match self.entries.iter().position(|entry| entry.key == key) {
            Some(index) => index,
            None => {
                let insert: InsertEntryFn = Self::insert_entry;
                std::hint::black_box(insert)(
                    self, shaper, params, features, face_index, key, scratch,
                )
            }
        };
        let entry = &mut self.entries[index];
        let face_index = entry.face;
        let face = &mut self.faces[face_index];
        let Some(lut) = entry.lut.as_deref() else {
            return None;
        };
        let (unchecked, interacts) = scan_pairs(face, bytes);
        if unchecked == 0 && !interacts {
            return Some(finish(lut, bytes, trim, clusters));
        }
        if bytes.len() <= 64
            && unchecked >= 2
            && !interacts
            && std::hint::black_box(verify_batch as VerifyBatchFn)(
                shaper, params, features, lut, face, bytes, scratch,
            )
        {
            return Some(finish(lut, bytes, trim, clusters));
        }
        let resolve: ResolvePairsFn = resolve_pairs;
        std::hint::black_box(resolve)(
            shaper, params, features, face, entry, bytes, trim, clusters, scratch,
        )
    }

    /// Forget all cached faces and sizes after a font registry change.
    #[cold]
    #[inline(never)]
    fn reset(&mut self, generation: u32) {
        self.generation = generation;
        self.entries.clear();
        self.faces.clear();
    }

    /// Add a face with empty pair verdicts and return its index.
    #[cold]
    #[inline(never)]
    fn insert_face(&mut self, face_key: FaceKey) -> usize {
        if self.faces.len() >= MAX_FACES {
            self.faces.clear();
            self.entries.clear();
        }
        self.faces.push(FaceEntry::new(face_key));
        self.faces.len() - 1
    }

    /// Build the LUT of a new size, add its entry and return its index.
    #[cold]
    #[inline(never)]
    fn insert_entry(
        &mut self,
        shaper: &mut Shaper,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
        face_index: usize,
        key: LutKey,
        scratch: &mut ShapedBuffer,
    ) -> usize {
        let face = &mut self.faces[face_index];
        let lut = build_and_verify(shaper, params, features, face, scratch);
        if self.entries.len() >= MAX_LUTS {
            self.entries.clear();
        }
        self.entries.push(AsciiEntry {
            key,
            face: face_index,
            lut: lut.map(Box::new),
            state: Box::new(AsciiEntryState {
                verified: [0; PAIR_WORDS],
                kerned: [0; PAIR_WORDS],
                pairs: FxHashMap::default(),
            }),
        });
        self.entries.len() - 1
    }
}

/// Count unchecked adjacent non-space pairs and note a known interacting one.
fn scan_pairs(face: &FaceEntry, bytes: &[u8]) -> (usize, bool) {
    let mut unchecked = 0usize;
    let mut interacts = false;
    let Some((&first_byte, rest)) = bytes.split_first() else {
        return (unchecked, interacts);
    };
    let mut first = first_byte;
    for &second in rest {
        let skip = first == b' ' || second == b' ';
        let (word, mask) = pair_bit(first, second);
        let known = face.no_interact[word] & mask != 0;
        let hit = face.interacts[word] & mask != 0;
        let count = !skip && !known && !hit;
        unchecked += std::hint::select_unpredictable(count, 1usize, 0);
        interacts |= !skip && hit && !known;
        first = second;
    }
    (unchecked, interacts)
}

/// Mark every adjacent non-space pair of the word as probed with no interaction.
fn mark_checked(face: &mut FaceEntry, bytes: &[u8]) {
    for window in bytes.windows(2) {
        let (first, second) = (window[0], window[1]);
        if first == b' ' || second == b' ' {
            continue;
        }
        let (word, mask) = pair_bit(first, second);
        face.no_interact[word] |= mask;
    }
}

/// Verify a word by shaping it once, then mark its pairs as non-interacting.
#[cold]
#[inline(never)]
fn verify_batch(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    lut: &AsciiAdvanceLut,
    face: &mut FaceEntry,
    bytes: &[u8],
    scratch: &mut ShapedBuffer,
) -> bool {
    if !batch_matches(shaper, params, features, lut, bytes, scratch) {
        return false;
    }
    mark_checked(face, bytes);
    true
}

/// Resolve every interacting or unchecked pair of a word, then sum its advances.
#[cold]
#[inline(never)]
fn resolve_pairs(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    face: &mut FaceEntry,
    entry: &mut AsciiEntry,
    bytes: &[u8],
    trim: usize,
    clusters: bool,
    scratch: &mut ShapedBuffer,
) -> Option<(f32, f32, f32, f32, f32)> {
    let Some(lut) = entry.lut.as_deref() else {
        return None;
    };
    let mut has_kern = false;
    for window in bytes.windows(2) {
        let (first, second) = (window[0], window[1]);
        let (word, mask) = pair_bit(first, second);
        if face.no_interact[word] & mask != 0 {
            continue;
        }
        if face.interacts[word] & mask == 0
            && !face.pair_interacts(shaper, params, first, second, lut)
        {
            continue;
        }
        if entry.state.verified[word] & mask != 0 {
            continue;
        }
        if entry.state.kerned[word] & mask != 0 {
            has_kern = true;
            continue;
        }
        let pair = u16::from(first) << 8 | u16::from(second);
        let cached = entry.state.pairs.get(&pair).copied();
        let kern = match cached {
            Some(kern) => kern,
            None => {
                let built = build_pair(shaper, params, features, lut, first, second, scratch, face);
                entry.state.pairs.insert(pair, built);
                built
            }
        };
        let Some(kern) = kern else {
            return None;
        };
        if kern.flags == 0 {
            entry.state.verified[word] |= mask;
        } else {
            entry.state.kerned[word] |= mask;
            has_kern = true;
        }
    }
    if has_kern {
        return sum_kerned(lut, &entry.state.pairs, bytes, trim, clusters);
    }
    Some(finish(lut, bytes, trim, clusters))
}

/// Whether shaping the whole word yields exactly the cached single glyphs in order.
fn batch_matches(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    lut: &AsciiAdvanceLut,
    bytes: &[u8],
    scratch: &mut ShapedBuffer,
) -> bool {
    let word_spacing = if bytes.contains(&b' ') { 0.0 } else { 1.0 };
    let batch_params = ShapeRunParams {
        text: params.text,
        source_offset: 0,
        word_spacing,
        ..*params
    };
    let (glyph_mark, run_mark) = (scratch.glyphs.len(), scratch.runs.len());
    shaper.shape_run_with_features(batch_params, features, scratch);
    let glyphs = &scratch.glyphs[glyph_mark..];
    let ok = glyphs.len() == bytes.len()
        && glyphs
            .iter()
            .zip(bytes)
            .enumerate()
            .all(|(index, (glyph, &byte))| {
                let single = &lut.glyphs[ascii_index(byte)];
                glyph.cluster == index as u32 && single_matches(glyph, single)
            });
    scratch.glyphs.truncate(glyph_mark);
    scratch.runs.truncate(run_mark);
    ok
}

fn usable(
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    context: ShapeContext<'_>,
) -> bool {
    context == ShapeContext::default()
        && features == &ShapeFeatures::default()
        && params.letter_spacing == 0.0
        && params.word_spacing == 0.0
        && !params.is_rtl
        && !params.is_vertical
        && params.font_size_px.is_finite()
        && params.font_size_px > 0.0
        && (!params.font_bytes.is_empty() || params.font_blob.is_some())
        && !params.text.is_empty()
        && printable_ascii(params.text.as_bytes())
}

/// Whether every byte is printable ASCII.
#[inline]
fn printable_ascii(bytes: &[u8]) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let tail = {
        use core::arch::wasm32::{u8x16_bitmask, u8x16_ge, u8x16_le, u8x16_splat, v128_and};
        let lo = u8x16_splat(FIRST);
        let hi = u8x16_splat(LAST);
        let (chunks, tail) = bytes.as_chunks::<16>();
        for chunk in chunks {
            let value = load_v128(chunk);
            let ok = v128_and(u8x16_ge(value, lo), u8x16_le(value, hi));
            if u8x16_bitmask(ok) != 0xFFFF {
                return false;
            }
        }
        tail
    };
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let tail = bytes;
    tail.iter().all(|&byte| (FIRST..=LAST).contains(&byte))
}

/// A 16-byte unaligned load; LLVM lowers `u64x2` of two little-endian words to `v128.load`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn load_v128(chunk: &[u8; 16]) -> core::arch::wasm32::v128 {
    let lo = u64::from_le_bytes([
        chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
    ]);
    let hi = u64::from_le_bytes([
        chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
    ]);
    core::arch::wasm32::u64x2(lo, hi)
}

fn face_key_of(params: &ShapeRunParams<'_>) -> FaceKey {
    FaceKey {
        font_id: params.font_id,
        face_index: params.face_index,
        font_generation: params.font_generation,
        weight_bits: params.options.weight.to_bits(),
        optical_size: params.options.optical_size,
        kerning: params.options.kerning,
        ligatures: params.options.ligatures,
    }
}

fn key_of(params: &ShapeRunParams<'_>) -> LutKey {
    LutKey {
        font_id: params.font_id,
        face_index: params.face_index,
        font_generation: params.font_generation,
        font_size_bits: params.font_size_px.to_bits(),
        weight_bits: params.options.weight.to_bits(),
        optical_size: params.options.optical_size,
        kerning: params.options.kerning,
        ligatures: params.options.ligatures,
    }
}

/// Build and verify the table for a size, scaling the face's unit table when it fits.
#[cold]
#[inline(never)]
fn build_and_verify(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    face: &mut FaceEntry,
    scratch: &mut ShapedBuffer,
) -> Option<AsciiAdvanceLut> {
    let scaled = match &face.unit {
        UnitLut::Usable(unit) => Some(scale_unit_lut(unit, params.font_size_px)),
        UnitLut::Unusable => None,
        UnitLut::Untried => {
            let unit = build_unit_lut(shaper, params, features, scratch);
            if let Some(unit) = unit {
                let scaled = scale_unit_lut(&unit, params.font_size_px);
                if probes_ok(shaper, params, features, &scaled, face, scratch) {
                    face.unit = UnitLut::Usable(Box::new(unit));
                    return Some(scaled);
                }
            }
            face.unit = UnitLut::Unusable;
            face.no_interact = [0; PAIR_WORDS];
            face.interacts = [0; PAIR_WORDS];
            None
        }
    };
    if let Some(scaled) = scaled {
        if probes_ok(shaper, params, features, &scaled, face, scratch) {
            return Some(scaled);
        }
    }
    let built = build_lut(shaper, params, features, scratch)?;
    if !probes_ok(shaper, params, features, &built, face, scratch) {
        return None;
    }
    Some(built)
}

/// Shape every printable ASCII character alone at one pixel of font size.
#[cold]
#[inline(never)]
fn build_unit_lut(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    scratch: &mut ShapedBuffer,
) -> Option<AsciiAdvanceLut> {
    let unit_params = ShapeRunParams {
        font_size_px: 1.0,
        ..*params
    };
    build_lut(shaper, &unit_params, features, scratch)
}

/// Scale the unit table to a font size, as shaping scales each glyph's unit advance.
#[cold]
#[inline(never)]
fn scale_unit_lut(unit: &AsciiAdvanceLut, font_size_px: f32) -> AsciiAdvanceLut {
    let mut lut = *unit;
    for advance in &mut lut.advances {
        *advance *= font_size_px;
    }
    for glyph in &mut lut.glyphs {
        glyph.x_advance *= font_size_px;
        glyph.y_advance *= font_size_px;
        glyph.x_offset *= font_size_px;
        glyph.y_offset *= font_size_px;
    }
    lut
}

/// Shape every printable ASCII character alone; one glyph each keeps the sum additive.
#[cold]
#[inline(never)]
fn build_lut(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    scratch: &mut ShapedBuffer,
) -> Option<AsciiAdvanceLut> {
    let mut advances = [0.0f32; COUNT];
    let mut glyphs = [SingleGlyph::ZERO; COUNT];
    let mut single = [0u8; 1];
    for (index, byte) in (FIRST..=LAST).enumerate() {
        single[0] = byte;
        let text = std::str::from_utf8(&single).ok()?;
        // A non-zero word spacing keeps single characters out of the glyph cache; only the
        // space character sees it, and that one keeps zero.
        let word_spacing = if byte == b' ' { 0.0 } else { 1.0 };
        let single_params = ShapeRunParams {
            text,
            source_offset: 0,
            word_spacing,
            ..*params
        };
        let (glyph_mark, run_mark) = (scratch.glyphs.len(), scratch.runs.len());
        shaper.shape_run_with_features(single_params, features, scratch);
        let run = scratch.runs.get(run_mark).copied();
        let glyph = scratch.glyphs.get(glyph_mark).copied();
        let valid = run.is_some_and(|run| run.glyph_len == 1 && run.advance.is_finite())
            && glyph.is_some_and(|glyph| {
                glyph.x_advance.is_finite()
                    && glyph.y_advance.is_finite()
                    && glyph.x_offset.is_finite()
                    && glyph.y_offset.is_finite()
            });
        let advance = run.map_or(0.0, |run| run.advance);
        if let Some(glyph) = glyph {
            glyphs[index] = SingleGlyph {
                glyph_id: glyph.glyph_id,
                x_advance: glyph.x_advance,
                y_advance: glyph.y_advance,
                x_offset: glyph.x_offset,
                y_offset: glyph.y_offset,
            };
        }
        scratch.glyphs.truncate(glyph_mark);
        scratch.runs.truncate(run_mark);
        if !valid {
            return None;
        }
        advances[index] = advance;
    }
    Some(AsciiAdvanceLut { advances, glyphs })
}

/// Check representative ASCII runs; a ligature probe that interacts pairwise is left to runs.
#[cold]
#[inline(never)]
fn probes_ok(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    lut: &AsciiAdvanceLut,
    face: &mut FaceEntry,
    scratch: &mut ShapedBuffer,
) -> bool {
    PROBES.iter().all(|&(probe, strict)| {
        if strict {
            return probe_runs_match(shaper, params, features, lut, probe, face, scratch);
        }
        probe_matches(shaper, params, features, lut, probe, scratch)
            || has_pair_interaction(shaper, params, probe, face, lut)
    })
}

/// Split a probe at interacting pairs; each piece must sum exactly, and interacting pairs are
/// left to `measure`, which checks every adjacent pair of the word it sums.
#[cold]
#[inline(never)]
fn probe_runs_match(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    lut: &AsciiAdvanceLut,
    probe: &str,
    face: &mut FaceEntry,
    scratch: &mut ShapedBuffer,
) -> bool {
    if probe_matches(shaper, params, features, lut, probe, scratch) {
        return true;
    }
    let bytes = probe.as_bytes();
    let mut start = 0;
    for offset in 0..bytes.len().saturating_sub(1) {
        if !face.pair_interacts(shaper, params, bytes[offset], bytes[offset + 1], lut) {
            continue;
        }
        if !probe_matches(
            shaper,
            params,
            features,
            lut,
            &probe[start..=offset],
            scratch,
        ) {
            return false;
        }
        start = offset + 1;
    }
    probe_matches(shaper, params, features, lut, &probe[start..], scratch)
}

#[cold]
#[inline(never)]
fn probe_matches(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    lut: &AsciiAdvanceLut,
    probe: &str,
    scratch: &mut ShapedBuffer,
) -> bool {
    let expected = sum_advances(lut, probe.as_bytes(), probe.len()).0;
    // A non-zero word spacing keeps a short probe out of the word-shape cache; probes with a
    // space are long enough that the cache skips them by length.
    let word_spacing = if probe.contains(' ') { 0.0 } else { 1.0 };
    let probe_params = ShapeRunParams {
        text: probe,
        source_offset: 0,
        word_spacing,
        ..*params
    };
    let (glyph_mark, run_mark) = (scratch.glyphs.len(), scratch.runs.len());
    shaper.shape_run_with_features(probe_params, features, scratch);
    let advance: f32 = scratch.runs[run_mark..].iter().map(|run| run.advance).sum();
    scratch.glyphs.truncate(glyph_mark);
    scratch.runs.truncate(run_mark);
    advance.to_bits() == expected.to_bits()
}

#[cold]
#[inline(never)]
fn has_pair_interaction(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    probe: &str,
    face: &mut FaceEntry,
    lut: &AsciiAdvanceLut,
) -> bool {
    let bytes = probe.as_bytes();
    for offset in 0..bytes.len().saturating_sub(1) {
        if face.pair_interacts(shaper, params, bytes[offset], bytes[offset + 1], lut) {
            return true;
        }
    }
    false
}

#[inline]
fn finish(
    lut: &AsciiAdvanceLut,
    bytes: &[u8],
    trim: usize,
    clusters: bool,
) -> (f32, f32, f32, f32, f32) {
    let (head, tail) = bytes.split_at(trim.min(bytes.len()));
    let (mut total, mut trailing, mut widest) = (0.0f32, 0.0f32, 0.0f32);
    for &byte in head {
        let advance = advance_at(lut, byte);
        total += advance;
        if clusters {
            widest = widest.max(advance);
        }
    }
    for &byte in tail {
        let advance = advance_at(lut, byte);
        total += advance;
        trailing += advance;
        if clusters {
            widest = widest.max(advance);
        }
    }
    if !clusters || bytes.is_empty() {
        return (total, trailing, 0.0, 0.0, 0.0);
    }
    let first = advance_at(lut, bytes[0]);
    let last = advance_at(lut, bytes[bytes.len() - 1]);
    (total, trailing, first, last, widest)
}

fn sum_advances(lut: &AsciiAdvanceLut, bytes: &[u8], trim: usize) -> (f32, f32) {
    let (head, tail) = bytes.split_at(trim.min(bytes.len()));
    let mut total = 0.0f32;
    for &byte in head {
        total += advance_at(lut, byte);
    }
    let mut trailing = 0.0f32;
    for &byte in tail {
        let advance = advance_at(lut, byte);
        total += advance;
        trailing += advance;
    }
    (total, trailing)
}

/// Sum the per-glyph advances of an ASCII word with verified kerning pairs applied.
/// Returns None when one glyph has both a left and a right adjustment that cannot add up.
#[cold]
#[inline(never)]
fn sum_kerned(
    lut: &AsciiAdvanceLut,
    pairs: &FxHashMap<u16, Option<PairKern>>,
    bytes: &[u8],
    trim: usize,
    clusters: bool,
) -> Option<(f32, f32, f32, f32, f32)> {
    let (mut total, mut trailing) = (0.0f32, 0.0f32);
    let (mut first, mut last, mut widest) = (0.0f32, 0.0f32, 0.0f32);
    let mut left: Option<PairKern> = None;
    for (index, &byte) in bytes.iter().enumerate() {
        let right = bytes
            .get(index + 1)
            .and_then(|&next| pairs.get(&(u16::from(byte) << 8 | u16::from(next))))
            .copied()
            .flatten();
        let advance = glyph_advance(lut, byte, left, right)?;
        left = right;
        if index == 0 {
            first = advance;
        }
        last = advance;
        widest = widest.max(advance);
        total += advance;
        if index >= trim {
            trailing += advance;
        }
    }
    let (first, last, widest) = clusters
        .then_some((first, last, widest))
        .unwrap_or_default();
    Some((total, trailing, first, last, widest))
}

fn glyph_advance(
    lut: &AsciiAdvanceLut,
    byte: u8,
    left: Option<PairKern>,
    right: Option<PairKern>,
) -> Option<f32> {
    let right = right.filter(|kern| kern.flags & 1 != 0);
    let left = left.filter(|kern| kern.flags & 2 != 0);
    match (left, right) {
        (Some(_), Some(_)) => None,
        (None, Some(kern)) => Some(kern.first),
        (Some(kern), None) => Some(kern.second),
        (None, None) => Some(advance_at(lut, byte)),
    }
}

/// Resolve one interacting pair as additive kerning, or None to leave it to shaping.
#[cold]
#[inline(never)]
fn build_pair(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    lut: &AsciiAdvanceLut,
    first: u8,
    second: u8,
    scratch: &mut ShapedBuffer,
    face: &mut FaceEntry,
) -> Option<PairKern> {
    if first == b' ' || second == b' ' {
        return None;
    }
    let (first_advance, second_advance) = match joined_pair_advances(face, params, first, second) {
        Some(advances) => advances,
        None => face.pair_advances(shaper, params, features, first, second, scratch)?,
    };
    let mut flags = 0u8;
    if first_advance.to_bits() != advance_at(lut, first).to_bits() {
        flags |= 1;
    }
    if second_advance.to_bits() != advance_at(lut, second).to_bits() {
        flags |= 2;
    }
    let kern = PairKern {
        first: first_advance,
        second: second_advance,
        flags,
    };
    let before = face.neutral_neighbor(shaper, params, first, true, lut)?;
    let after = face.neutral_neighbor(shaper, params, second, false, lut)?;
    let base_before = advance_at(lut, before);
    let base_after = advance_at(lut, after);
    let ok = probe_three(
        shaper,
        params,
        features,
        [before, first, second],
        [base_before, kern.first, kern.second],
        scratch,
    ) && probe_three(
        shaper,
        params,
        features,
        [first, second, after],
        [kern.first, kern.second, base_after],
        scratch,
    );
    ok.then_some(kern)
}

/// Advances of a joined pair that `shape_interacts` already shaped at this size.
#[cold]
#[inline(never)]
fn joined_pair_advances(
    face: &FaceEntry,
    params: &ShapeRunParams<'_>,
    first: u8,
    second: u8,
) -> Option<(f32, f32)> {
    let pair = u16::from(first) << 8 | u16::from(second);
    if face.joined_probe != Some((pair, params.font_size_px.to_bits())) {
        return None;
    }
    let glyphs = face.joined.glyphs.as_slice();
    if glyphs.len() != 2 || glyphs[0].cluster != 0 || glyphs[1].cluster != 1 {
        return None;
    }
    if !glyphs[0].x_advance.is_finite() || !glyphs[1].x_advance.is_finite() {
        return None;
    }
    Some((glyphs[0].x_advance, glyphs[1].x_advance))
}

impl FaceEntry {
    /// Advances of a joined pair at this size, scaled from the face's unit advances when known.
    #[cold]
    #[inline(never)]
    fn pair_advances(
        &mut self,
        shaper: &mut Shaper,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
        first: u8,
        second: u8,
        scratch: &mut ShapedBuffer,
    ) -> Option<(f32, f32)> {
        if !matches!(&self.unit, UnitLut::Usable(_)) {
            return pair_advances(shaper, params, features, first, second, scratch);
        }
        let pair = u16::from(first) << 8 | u16::from(second);
        let unit = match self.unit_pairs.get(&pair).copied() {
            Some(unit) => unit,
            None => {
                let unit_params = ShapeRunParams {
                    font_size_px: 1.0,
                    ..*params
                };
                let unit = pair_advances(shaper, &unit_params, features, first, second, scratch)?;
                self.unit_pairs.insert(pair, unit);
                unit
            }
        };
        Some((unit.0 * params.font_size_px, unit.1 * params.font_size_px))
    }
}

/// Scaled advances of the two glyphs that the pair shapes to, when it does not ligate.
#[cold]
#[inline(never)]
fn pair_advances(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    first: u8,
    second: u8,
    scratch: &mut ShapedBuffer,
) -> Option<(f32, f32)> {
    let bytes = [first, second];
    let text = std::str::from_utf8(&bytes).ok()?;
    let mut out = [0.0f32; 2];
    probe_advances(shaper, params, features, text, &mut out, scratch).then_some((out[0], out[1]))
}

/// Check that a three-character probe shapes to the predicted glyph advances.
#[cold]
#[inline(never)]
fn probe_three(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    text: [u8; 3],
    expected: [f32; 3],
    scratch: &mut ShapedBuffer,
) -> bool {
    let Ok(text) = std::str::from_utf8(&text) else {
        return false;
    };
    let mut out = [0.0f32; 3];
    probe_advances(shaper, params, features, text, &mut out, scratch)
        && out
            .iter()
            .zip(expected)
            .all(|(got, want)| got.to_bits() == want.to_bits())
}

/// Shape a short ASCII probe out of the word cache and collect each glyph's advance.
#[cold]
#[inline(never)]
fn probe_advances(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    text: &str,
    out: &mut [f32],
    scratch: &mut ShapedBuffer,
) -> bool {
    let probe_params = ShapeRunParams {
        text,
        source_offset: 0,
        word_spacing: 1.0,
        ..*params
    };
    let (glyph_mark, run_mark) = (scratch.glyphs.len(), scratch.runs.len());
    shaper.shape_run_with_features(probe_params, features, scratch);
    let glyphs = &scratch.glyphs[glyph_mark..];
    let ok = glyphs.len() == out.len()
        && glyphs
            .iter()
            .enumerate()
            .all(|(index, glyph)| glyph.cluster == index as u32 && glyph.x_advance.is_finite());
    if ok {
        for (slot, glyph) in out.iter_mut().zip(glyphs) {
            *slot = glyph.x_advance;
        }
    }
    scratch.glyphs.truncate(glyph_mark);
    scratch.runs.truncate(run_mark);
    ok
}
