// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bit-exact ASCII advances for advance-only measurement, built from the shaper itself.

use wave_text::shape::{CapsMode, ShapeContext, ShapeFeatures, ShapeRunParams, ShapedBuffer, Shaper};

const FIRST: u8 = 0x20;
const LAST: u8 = 0x7E;
const COUNT: usize = (LAST - FIRST + 1) as usize;
const PAIR_WORDS: usize = (COUNT * COUNT).div_ceil(64);
const MAX_LUTS: usize = 32;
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

#[derive(Debug)]
struct AsciiEntry {
    key: LutKey,
    /// None when the font is not additive over ASCII, so later runs skip the probes.
    lut: Option<AsciiAdvanceLut>,
    /// One bit per ordered pair of printable ASCII bytes checked as non-interacting.
    verified: [u64; PAIR_WORDS],
}

/// ASCII advance tables of one layout pass, invalidated when the font registry changes.
#[derive(Debug, Default)]
pub(super) struct AsciiLuts {
    generation: u32,
    entries: Vec<AsciiEntry>,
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
        let text = params.text;
        let bytes = text.as_bytes();
        if self.generation != params.font_generation {
            self.generation = params.font_generation;
            self.entries.clear();
        }
        let key = key_of(params);
        let index = match self.entries.iter().position(|entry| entry.key == key) {
            Some(index) => index,
            None => {
                let built = build_lut(shaper, params, features, scratch);
                let lut = match built {
                    Some(lut) if probes_ok(shaper, params, features, &lut, scratch) => Some(lut),
                    _ => None,
                };
                if self.entries.len() >= MAX_LUTS {
                    self.entries.clear();
                }
                self.entries.push(AsciiEntry {
                    key,
                    lut,
                    verified: [0; PAIR_WORDS],
                });
                self.entries.len() - 1
            }
        };
        let entry = &mut self.entries[index];
        let lut = match entry.lut {
            Some(lut) => lut,
            None => return None,
        };
        for (offset, window) in bytes.windows(2).enumerate() {
            let bit = usize::from(window[0] - FIRST) * COUNT + usize::from(window[1] - FIRST);
            let (word, mask) = (bit / 64, 1u64 << (bit % 64));
            if entry.verified[word] & mask != 0 {
                continue;
            }
            if shaper.graphemes_interact(
                *params,
                &text[offset..offset + 1],
                &text[offset + 1..offset + 2],
            ) {
                return None;
            }
            entry.verified[word] |= mask;
        }
        let (width, trailing) = sum_advances(&lut, bytes, trim);
        let (first, last, widest) = if clusters {
            extents(&lut, bytes)
        } else {
            (0.0, 0.0, 0.0)
        };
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
        && params.source_offset == 0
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
    scratch: &mut ShapedBuffer,
) -> bool {
    PROBES.iter().all(|&(probe, strict)| {
        if strict {
            return probe_runs_match(shaper, params, features, lut, probe, scratch);
        }
        probe_matches(shaper, params, features, lut, probe, scratch)
            || has_pair_interaction(shaper, params, probe)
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
    scratch: &mut ShapedBuffer,
) -> bool {
    let mut start = 0;
    for offset in 0..probe.len().saturating_sub(1) {
        let interacts = shaper.graphemes_interact(
            *params,
            &probe[offset..offset + 1],
            &probe[offset + 1..offset + 2],
        );
        if !interacts {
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

fn has_pair_interaction(shaper: &mut Shaper, params: &ShapeRunParams<'_>, probe: &str) -> bool {
    (0..probe.len().saturating_sub(1)).any(|offset| {
        shaper.graphemes_interact(
            *params,
            &probe[offset..offset + 1],
            &probe[offset + 1..offset + 2],
        )
    })
}

fn extents(lut: &AsciiAdvanceLut, bytes: &[u8]) -> (f32, f32, f32) {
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
