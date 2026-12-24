// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bit-exact ASCII advances for advance-only measurement, built from the shaper itself.

use rustc_hash::FxHashMap;
use wave_text::shape::{CapsMode, ShapeContext, ShapeFeatures, ShapeRunParams, ShapedBuffer, Shaper};

const FIRST: u8 = 0x20;
const LAST: u8 = 0x7E;
const COUNT: usize = (LAST - FIRST + 1) as usize;
const PAIR_WORDS: usize = (COUNT * COUNT).div_ceil(64);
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

/// Scaled advances of the printable ASCII characters for one font, size and shaping setup.
#[derive(Clone, Copy, Debug)]
struct AsciiAdvanceLut {
    advances: [f32; COUNT],
}

const _: () = assert!(std::mem::size_of::<AsciiAdvanceLut>() == 380);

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

/// Pair interaction verdicts and neutral neighbours, shared by every size of one face.
#[derive(Debug)]
struct FaceEntry {
    key: FaceKey,
    /// One bit per ordered pair of printable ASCII bytes already probed.
    checked: [u64; PAIR_WORDS],
    /// One bit per ordered pair that shapes differently together than apart.
    interacts: [u64; PAIR_WORDS],
    /// Neutral neighbour before a character, 0 unknown, 0xff none found.
    neutral_before: [u8; COUNT],
    /// Neutral neighbour after a character, 0 unknown, 0xff none found.
    neutral_after: [u8; COUNT],
    /// Reusable buffers of the pair probe, so a probe allocates nothing.
    joined: ShapedBuffer,
    apart: ShapedBuffer,
}

impl FaceEntry {
    fn new(key: FaceKey) -> Self {
        Self {
            key,
            checked: [0; PAIR_WORDS],
            interacts: [0; PAIR_WORDS],
            neutral_before: [0; COUNT],
            neutral_after: [0; COUNT],
            joined: ShapedBuffer::default(),
            apart: ShapedBuffer::default(),
        }
    }

    /// Whether the pair shapes differently together than apart, probed once per face.
    fn pair_interacts(
        &mut self,
        shaper: &mut Shaper,
        params: &ShapeRunParams<'_>,
        first: u8,
        second: u8,
    ) -> bool {
        let bit = usize::from(first - FIRST) * COUNT + usize::from(second - FIRST);
        let (word, mask) = (bit / 64, 1u64 << (bit % 64));
        if self.checked[word] & mask == 0 {
            let interacts = self.shape_interacts(shaper, params, first, second);
            self.checked[word] |= mask;
            if interacts {
                self.interacts[word] |= mask;
            }
            return interacts;
        }
        self.interacts[word] & mask != 0
    }

    /// Shape the pair joined and apart, as the shaper's own pair check does.
    fn shape_interacts(
        &mut self,
        shaper: &mut Shaper,
        params: &ShapeRunParams<'_>,
        first: u8,
        second: u8,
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
        let first_bytes = [first];
        let second_bytes = [second];
        let (Ok(joined_text), Ok(first_text), Ok(second_text)) = (
            std::str::from_utf8(&joined_bytes),
            std::str::from_utf8(&first_bytes),
            std::str::from_utf8(&second_bytes),
        ) else {
            return true;
        };
        let joined_params = ShapeRunParams {
            text: joined_text,
            source_offset: 0,
            word_spacing: 1.0,
            ..*params
        };
        let first_params = ShapeRunParams {
            text: first_text,
            source_offset: 0,
            word_spacing: 1.0,
            ..*params
        };
        let second_params = ShapeRunParams {
            text: second_text,
            source_offset: 1,
            word_spacing: 1.0,
            ..*params
        };
        let (joined, apart) = (&mut self.joined, &mut self.apart);
        joined.clear();
        apart.clear();
        shaper.shape_run_with_features(joined_params, &features, joined);
        shaper.shape_run_with_features(first_params, &features, apart);
        shaper.shape_run_with_features(second_params, &features, apart);
        for glyph in joined.glyphs.iter_mut().chain(apart.glyphs.iter_mut()) {
            glyph.flags = 0;
        }
        joined.glyphs != apart.glyphs
    }

    /// A printable non-space byte that shapes apart from a character on the given side.
    fn neutral_neighbor(
        &mut self,
        shaper: &mut Shaper,
        params: &ShapeRunParams<'_>,
        ch: u8,
        before: bool,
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
                if !self.pair_interacts(shaper, params, left, right) {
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

#[derive(Debug)]
struct AsciiEntry {
    key: LutKey,
    face: usize,
    /// None when the font is not additive over ASCII, so later runs skip the probes.
    lut: Option<AsciiAdvanceLut>,
    /// One bit per interacting pair resolved with no advance effect at this size.
    verified: [u64; PAIR_WORDS],
    /// One bit per interacting pair accepted as a kerning pair at this size.
    kerned: [u64; PAIR_WORDS],
    /// Interacting pairs resolved once: additive kerning, or None to leave them to shaping.
    pairs: FxHashMap<u16, Option<PairKern>>,
}

/// ASCII advance tables of one layout pass, invalidated when the font registry changes.
#[derive(Debug, Default)]
pub(super) struct AsciiLuts {
    generation: u32,
    entries: Vec<AsciiEntry>,
    faces: Vec<FaceEntry>,
}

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
            self.generation = params.font_generation;
            self.entries.clear();
            self.faces.clear();
        }
        let face_key = face_key_of(params);
        let face_index = match self.faces.iter().position(|face| face.key == face_key) {
            Some(index) => index,
            None => {
                if self.faces.len() >= MAX_FACES {
                    self.faces.clear();
                    self.entries.clear();
                }
                self.faces.push(FaceEntry::new(face_key));
                self.faces.len() - 1
            }
        };
        let key = key_of(params);
        let index = match self.entries.iter().position(|entry| entry.key == key) {
            Some(index) => index,
            None => {
                let built = build_lut(shaper, params, features, scratch);
                let face = &mut self.faces[face_index];
                let lut = match built {
                    Some(lut) if probes_ok(shaper, params, features, &lut, face, scratch) => {
                        Some(lut)
                    }
                    _ => None,
                };
                if self.entries.len() >= MAX_LUTS {
                    self.entries.clear();
                }
                self.entries.push(AsciiEntry {
                    key,
                    face: face_index,
                    lut,
                    verified: [0; PAIR_WORDS],
                    kerned: [0; PAIR_WORDS],
                    pairs: FxHashMap::default(),
                });
                self.entries.len() - 1
            }
        };
        let entry = &mut self.entries[index];
        let Some(lut) = entry.lut.as_ref() else {
            return None;
        };
        let face_index = entry.face;
        let face = &mut self.faces[face_index];
        let mut has_kern = false;
        for window in bytes.windows(2) {
            let (first, second) = (window[0], window[1]);
            if !face.pair_interacts(shaper, params, first, second) {
                continue;
            }
            let bit = usize::from(first - FIRST) * COUNT + usize::from(second - FIRST);
            let (word, mask) = (bit / 64, 1u64 << (bit % 64));
            if entry.verified[word] & mask != 0 {
                continue;
            }
            if entry.kerned[word] & mask != 0 {
                has_kern = true;
                continue;
            }
            let pair = u16::from(first) << 8 | u16::from(second);
            let cached = entry.pairs.get(&pair).copied();
            let kern = match cached {
                Some(kern) => kern,
                None => {
                    let built =
                        build_pair(shaper, params, features, lut, first, second, scratch, face);
                    entry.pairs.insert(pair, built);
                    built
                }
            };
            let Some(kern) = kern else {
                return None;
            };
            if kern.flags == 0 {
                entry.verified[word] |= mask;
            } else {
                entry.kerned[word] |= mask;
                has_kern = true;
            }
        }
        if has_kern {
            return sum_kerned(lut, &entry.pairs, bytes, trim, clusters);
        }
        let (width, trailing) = sum_advances(lut, bytes, trim);
        let (first, last, widest) = extents(lut, bytes, clusters);
        Some((width, trailing, first, last, widest))
    }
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
        && params
            .text
            .bytes()
            .all(|byte| (FIRST..=LAST).contains(&byte))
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

/// Shape every printable ASCII character alone; one glyph each keeps the sum additive.
fn build_lut(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    scratch: &mut ShapedBuffer,
) -> Option<AsciiAdvanceLut> {
    let mut advances = [0.0f32; COUNT];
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
        let valid = run.is_some_and(|run| run.glyph_len == 1 && run.advance.is_finite());
        let advance = run.map_or(0.0, |run| run.advance);
        scratch.glyphs.truncate(glyph_mark);
        scratch.runs.truncate(run_mark);
        if !valid {
            return None;
        }
        advances[index] = advance;
    }
    Some(AsciiAdvanceLut { advances })
}

/// Check representative ASCII runs; a ligature probe that interacts pairwise is left to runs.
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
            || has_pair_interaction(shaper, params, probe, face)
    })
}

/// Split a probe at interacting pairs; each piece must sum exactly, and interacting pairs are
/// left to `measure`, which checks every adjacent pair of the word it sums.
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
        if !face.pair_interacts(shaper, params, bytes[offset], bytes[offset + 1]) {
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

fn has_pair_interaction(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    probe: &str,
    face: &mut FaceEntry,
) -> bool {
    let bytes = probe.as_bytes();
    for offset in 0..bytes.len().saturating_sub(1) {
        if face.pair_interacts(shaper, params, bytes[offset], bytes[offset + 1]) {
            return true;
        }
    }
    false
}

fn extents(lut: &AsciiAdvanceLut, bytes: &[u8], clusters: bool) -> (f32, f32, f32) {
    if !clusters {
        return (0.0, 0.0, 0.0);
    }
    let first = lut.advances[usize::from(bytes[0] - FIRST)];
    let last = lut.advances[usize::from(bytes[bytes.len() - 1] - FIRST)];
    let mut widest = 0.0f32;
    for &byte in bytes {
        widest = widest.max(lut.advances[usize::from(byte - FIRST)]);
    }
    (first, last, widest)
}

fn sum_advances(lut: &AsciiAdvanceLut, bytes: &[u8], trim: usize) -> (f32, f32) {
    let (mut total, mut trailing) = (0.0f32, 0.0f32);
    for (index, &byte) in bytes.iter().enumerate() {
        let advance = lut.advances[usize::from(byte - FIRST)];
        total += advance;
        if index >= trim {
            trailing += advance;
        }
    }
    (total, trailing)
}

/// Sum the per-glyph advances of an ASCII word with verified kerning pairs applied.
/// Returns None when one glyph has both a left and a right adjustment that cannot add up.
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
        (None, None) => Some(lut.advances[usize::from(byte - FIRST)]),
    }
}

/// Resolve one interacting pair as additive kerning, or None to leave it to shaping.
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
    let (first_advance, second_advance) =
        pair_advances(shaper, params, features, first, second, scratch)?;
    let mut flags = 0u8;
    if first_advance.to_bits() != lut.advances[usize::from(first - FIRST)].to_bits() {
        flags |= 1;
    }
    if second_advance.to_bits() != lut.advances[usize::from(second - FIRST)].to_bits() {
        flags |= 2;
    }
    let kern = PairKern {
        first: first_advance,
        second: second_advance,
        flags,
    };
    let before = face.neutral_neighbor(shaper, params, first, true)?;
    let after = face.neutral_neighbor(shaper, params, second, false)?;
    let base_before = lut.advances[usize::from(before - FIRST)];
    let base_after = lut.advances[usize::from(after - FIRST)];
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

/// Scaled advances of the two glyphs that the pair shapes to, when it does not ligate.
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
