// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Text 3 whitespace, UAX #9 bidi runs, UAX #14 line breaks and UAX #29 graphemes.

use std::sync::OnceLock;

use icu_segmenter::options::{LineBreakOptions, LineBreakStrictness, LineBreakWordOption};
use icu_segmenter::LineSegmenterBorrowed;
use unicode_bidi::{bidi_class, BidiClass, BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation;

use crate::line_dictionary::{dictionary_epoch, line_segmenter};

/// White-space processing mode corresponding to CSS `white-space`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WhiteSpaceMode {
    #[default]
    Normal,
    Nowrap,
    Pre,
    PreWrap,
    PreLine,
    BreakSpaces,
}

impl WhiteSpaceMode {
    /// Whether collapsible white space collapses to a single ASCII space.
    pub fn collapses_spaces(self) -> bool {
        matches!(self, Self::Normal | Self::Nowrap | Self::PreLine)
    }

    /// Whether line feeds and other segment breaks are preserved.
    pub fn preserves_newlines(self) -> bool {
        matches!(
            self,
            Self::Pre | Self::PreWrap | Self::PreLine | Self::BreakSpaces
        )
    }

    /// Whether soft wrap opportunities are allowed.
    pub fn allows_wrap(self) -> bool {
        matches!(
            self,
            Self::Normal | Self::PreWrap | Self::PreLine | Self::BreakSpaces
        )
    }
}

/// Collapsed text plus byte-level provenance and bidi-control metadata.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CollapsedText {
    /// Collapsed UTF-8 text.
    pub text: String,
    /// Source byte offset for each byte of `text`.
    pub source_map: Vec<u32>,
    /// True when non-empty `text` contains only Unicode bidi format controls.
    pub is_bidi_control_only: bool,
}

/// Append CSS Text 3 white-space collapsed bytes of `input` into caller-owned buffers.
/// Returns `true` when the appended slice is non-empty and contains only bidi controls.
pub fn collapse_whitespace_into(
    input: &str,
    mode: WhiteSpaceMode,
    trim_leading_space: bool,
    out_text: &mut String,
    out_map: Option<&mut Vec<u32>>,
) -> bool {
    let start_len = out_text.len();
    collapse_into(input, mode, trim_leading_space, out_text, out_map);
    is_bidi_control_only(&out_text[start_len..])
}

/// Append collapsed bytes of `input`, returning `(is_bidi_control_only, is_ascii)`.
pub fn collapse_whitespace_into_ascii_flag(
    input: &str,
    mode: WhiteSpaceMode,
    trim_leading_space: bool,
    out_text: &mut String,
) -> (bool, bool) {
    let start_len = out_text.len();
    collapse_into(input, mode, trim_leading_space, out_text, None);
    let slice = &out_text[start_len..];
    if is_ascii_bytes(slice.as_bytes()) {
        (false, true)
    } else {
        (is_bidi_control_only(slice), false)
    }
}

/// Collapsed output plus the per-byte source offsets a mapped caller asked for.
struct CollapseSink<'a> {
    out: &'a mut String,
    map: Option<&'a mut Vec<u32>>,
}

impl CollapseSink<'_> {
    #[inline]
    fn push_run(&mut self, text: &str, source_offset: usize) {
        if let Some(map) = self.map.as_deref_mut() {
            map.extend((0..text.len()).map(|byte| saturating_u32(source_offset + byte)));
        }
        self.out.push_str(text);
    }

    #[inline]
    fn push_collapsed(&mut self, byte: u8, source_offset: usize) {
        if let Some(map) = self.map.as_deref_mut() {
            map.push(saturating_u32(source_offset));
        }
        self.out.push(char::from(byte));
    }
}

/// The one white-space collapse path; `map` selects whether source offsets are recorded.
fn collapse_into(
    input: &str,
    mode: WhiteSpaceMode,
    trim_leading_space: bool,
    out: &mut String,
    map: Option<&mut Vec<u32>>,
) {
    if map.is_none() {
        out.reserve(input.len());
    }
    let mut sink = CollapseSink { out, map };
    if !mode.collapses_spaces() {
        copy_preserving_newlines(input, &mut sink);
        return;
    }
    if mode.preserves_newlines() {
        collapse_preserving_newlines(input, trim_leading_space, &mut sink);
        return;
    }
    collapse_single_line(input, trim_leading_space, &mut sink);
}

/// Find the first carriage return or form feed byte at or after `start`.
#[inline]
fn find_next_segment_break(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    let mut i = start;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{u8x16_bitmask, u8x16_eq, u8x16_splat};
        let cr = u8x16_splat(b'\r');
        let form_feed = u8x16_splat(0x0c);
        while i + 16 <= len {
            let Ok(chunk) = <&[u8; 16]>::try_from(&bytes[i..i + 16]) else {
                break;
            };
            let value = load_v128(chunk);
            let bits = u32::from(u8x16_bitmask(u8x16_eq(value, cr)))
                | u32::from(u8x16_bitmask(u8x16_eq(value, form_feed)));
            if bits != 0 {
                return i + bits.trailing_zeros() as usize;
            }
            i += 16;
        }
    }
    while i < len && !matches!(bytes[i], b'\r' | 0x0c) {
        i += 1;
    }
    i
}

fn copy_preserving_newlines(input: &str, sink: &mut CollapseSink<'_>) {
    let bytes = input.as_bytes();
    let mut run_start = 0;
    let mut i = find_next_segment_break(bytes, 0);
    while i < bytes.len() {
        sink.push_run(&input[run_start..i], run_start);
        let consumed = usize::from(bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n')) + 1;
        sink.push_collapsed(b'\n', i);
        i += consumed;
        run_start = i;
        i = find_next_segment_break(bytes, i);
    }
    sink.push_run(&input[run_start..], run_start);
}

fn collapse_single_line(input: &str, trim_leading_space: bool, sink: &mut CollapseSink<'_>) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len && is_ascii_whitespace_byte(bytes[i]) {
        i += 1;
    }
    if i > 0 && !trim_leading_space {
        sink.push_collapsed(b' ', 0);
    }
    while i < len {
        let run_start = i;
        i = find_next_collapse_point(bytes, i);
        sink.push_run(&input[run_start..i], run_start);
        if i == len {
            break;
        }
        let space_at = i;
        while i < len && is_ascii_whitespace_byte(bytes[i]) {
            i += 1;
        }
        sink.push_collapsed(b' ', space_at);
    }
}

fn collapse_preserving_newlines(
    input: &str,
    trim_leading_space: bool,
    sink: &mut CollapseSink<'_>,
) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let start_len = sink.out.len();
    let mut pending = None;
    let mut suppress_line_start = false;
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if matches!(b, b'\r' | b'\n' | 0x0c) {
            let consumed = usize::from(b == b'\r' && bytes.get(i + 1) == Some(&b'\n')) + 1;
            pending = None;
            sink.push_collapsed(b'\n', i);
            suppress_line_start = true;
            i += consumed;
            continue;
        }
        if b == b' ' || b == b'\t' {
            if !suppress_line_start && pending.is_none() {
                pending = Some(i);
            }
            i += 1;
            continue;
        }
        suppress_line_start = false;
        flush_pending_space(sink, &mut pending, trim_leading_space, start_len);
        let run_start = i;
        i = find_next_collapse_point(bytes, i);
        sink.push_run(&input[run_start..i], run_start);
    }
    flush_pending_space(sink, &mut pending, trim_leading_space, start_len);
}

fn flush_pending_space(
    sink: &mut CollapseSink<'_>,
    pending: &mut Option<usize>,
    trim_leading_space: bool,
    chunk_start: usize,
) {
    let Some(offset) = pending.take() else {
        return;
    };
    if trim_leading_space && sink.out.len() == chunk_start {
        return;
    }
    sink.push_collapsed(b' ', offset);
}

/// White space a collapsing mode folds, including the U+000C form-feed segment break.
#[inline]
fn is_ascii_whitespace_byte(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

/// Safe 16-byte unaligned load; LLVM lowers it to a single v128.load.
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

/// True when every byte is ASCII (`< 0x80`).
#[inline]
fn is_ascii_bytes(bytes: &[u8]) -> bool {
    let len = bytes.len();
    let mut i = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::i8x16_bitmask;
        while i + 16 <= len {
            let Ok(chunk) = <&[u8; 16]>::try_from(&bytes[i..i + 16]) else {
                break;
            };
            if i8x16_bitmask(load_v128(chunk)) != 0 {
                return false;
            }
            i += 16;
        }
    }
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    while i + 8 <= len {
        let Ok(chunk) = <&[u8; 8]>::try_from(&bytes[i..i + 8]) else {
            break;
        };
        if u64::from_le_bytes(*chunk) & HIGH_BITS != 0 {
            return false;
        }
        i += 8;
    }
    bytes[i..].iter().all(|&byte| byte < 0x80)
}

/// Byte equality mask within a 64-bit word, one high bit per matching byte.
#[inline]
fn swar_byte_eq(word: u64, byte: u8) -> u64 {
    const LOW_BITS: u64 = 0x0101_0101_0101_0101;
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    const LOW7_BITS: u64 = 0x7F7F_7F7F_7F7F_7F7F;
    let x = word ^ (u64::from(byte) * LOW_BITS);
    let nonzero = ((x & LOW7_BITS) + LOW7_BITS) | x;
    !nonzero & HIGH_BITS
}

/// Find the first whitespace byte that is not a lone space inside a word.
/// Returns `bytes.len()` when the remaining slice needs no collapsing.
#[inline]
fn find_next_collapse_point(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    if start >= len {
        return len;
    }
    let rest = &bytes[start..];
    let mut prev_was_space = false;
    let mut offset = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{u8x16_bitmask, u8x16_eq, u8x16_le, u8x16_splat};
        let limit = u8x16_splat(0x20);
        let space = u8x16_splat(b' ');
        while offset + 16 <= rest.len() {
            let Ok(chunk) = <&[u8; 16]>::try_from(&rest[offset..offset + 16]) else {
                break;
            };
            let value = load_v128(chunk);
            let low_bits = u32::from(u8x16_bitmask(u8x16_le(value, limit)));
            let sp_bits = u32::from(u8x16_bitmask(u8x16_eq(value, space)));
            let ctrl_bits = low_bits & !sp_bits;
            let bad_sp = sp_bits & ((sp_bits << 1) | u32::from(prev_was_space));
            if ctrl_bits != 0 || bad_sp != 0 {
                let scan_start = offset.saturating_sub(usize::from(prev_was_space));
                return scan_collapse_point(bytes, start + scan_start);
            }
            prev_was_space = (sp_bits & (1 << 15)) != 0;
            offset += 16;
        }
    }
    const LOW_BITS: u64 = 0x0101_0101_0101_0101;
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    while offset + 8 <= rest.len() {
        let Ok(chunk) = <&[u8; 8]>::try_from(&rest[offset..offset + 8]) else {
            break;
        };
        let word = u64::from_le_bytes(*chunk);
        // Bytes below 0x21 cover tabs, newlines, carriage returns and spaces; lone
        // spaces are cleared so plain prose never leaves the word-at-a-time loop.
        let low = word.wrapping_sub(LOW_BITS * 0x21) & !word & HIGH_BITS;
        let sp = swar_byte_eq(word, b' ');
        let ctrl = low & !sp;
        let carry = if prev_was_space { 0x80u64 } else { 0 };
        let double_sp = sp & ((sp << 8) | carry);
        let bits = ctrl | double_sp;
        if bits != 0 {
            let p = bits.trailing_zeros() as usize / 8;
            let at = start + offset + p;
            if double_sp & (0x80u64 << (p * 8)) != 0 {
                return at - 1;
            }
            if matches!(bytes[at], b'\t' | b'\n' | b'\r' | 0x0c) {
                // A space in front of it belongs to the same run of white space.
                return at - usize::from(at > start && bytes[at - 1] == b' ');
            }
            let scan_start = offset.saturating_sub(usize::from(prev_was_space));
            return scan_collapse_point(bytes, start + scan_start);
        }
        prev_was_space = (sp & (0x80u64 << 56)) != 0;
        offset += 8;
    }
    let tail_start = offset.saturating_sub(usize::from(prev_was_space));
    scan_collapse_point(bytes, start + tail_start)
}

#[inline]
fn scan_collapse_point(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    let mut pos = start;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{u8x16_bitmask, u8x16_eq, u8x16_splat};
        let tab = u8x16_splat(b'\t');
        let newline = u8x16_splat(b'\n');
        let cr = u8x16_splat(b'\r');
        let form_feed = u8x16_splat(0x0c);
        let space = u8x16_splat(b' ');
        while pos + 16 <= len {
            let Ok(chunk) = <&[u8; 16]>::try_from(&bytes[pos..pos + 16]) else {
                break;
            };
            let value = load_v128(chunk);
            let ctrl_mask = u32::from(u8x16_bitmask(u8x16_eq(value, tab)))
                | u32::from(u8x16_bitmask(u8x16_eq(value, newline)))
                | u32::from(u8x16_bitmask(u8x16_eq(value, cr)))
                | u32::from(u8x16_bitmask(u8x16_eq(value, form_feed)));
            let space_mask = u32::from(u8x16_bitmask(u8x16_eq(value, space)));
            let boundary = pos + 16 == len || is_ascii_whitespace_byte(bytes[pos + 16]);
            let next_ws_mask = ((space_mask | ctrl_mask) >> 1) | (u32::from(boundary) << 15);
            let hit_mask = ctrl_mask | (space_mask & next_ws_mask);
            if hit_mask != 0 {
                return pos + hit_mask.trailing_zeros() as usize;
            }
            pos += 16;
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        while pos + 8 <= len {
            let Ok(chunk) = <&[u8; 8]>::try_from(&bytes[pos..pos + 8]) else {
                break;
            };
            let word = u64::from_le_bytes(*chunk);
            let ctrl = swar_byte_eq(word, b'\t')
                | swar_byte_eq(word, b'\n')
                | swar_byte_eq(word, b'\r')
                | swar_byte_eq(word, 0x0c);
            let space = swar_byte_eq(word, b' ');
            let boundary = pos + 8 == len || is_ascii_whitespace_byte(bytes[pos + 8]);
            let next_ws = ((space | ctrl) >> 8) | if boundary { 0x80u64 << 56 } else { 0 };
            let hit = ctrl | (space & next_ws);
            if hit != 0 {
                return pos + (hit.trailing_zeros() as usize) / 8;
            }
            pos += 8;
        }
    }
    while pos < len {
        let b = bytes[pos];
        let next = bytes.get(pos + 1).copied().unwrap_or(0);
        let ctrl = u8::from(matches!(b, b'\t' | b'\n' | b'\r' | 0x0c));
        let space = u8::from(b == b' ');
        let next_ws = u8::from(pos + 1 == len) | u8::from(is_ascii_whitespace_byte(next));
        if (ctrl | (space & next_ws)) != 0 {
            return pos;
        }
        pos += 1;
    }
    len
}

/// Apply CSS Text 3 white-space collapsing to `input`.
pub fn collapse_whitespace(
    input: &str,
    mode: WhiteSpaceMode,
    trim_leading_space: bool,
) -> CollapsedText {
    let mut out = CollapsedText::default();
    out.text.reserve(input.len());
    out.source_map.reserve(input.len());
    collapse_into(
        input,
        mode,
        trim_leading_space,
        &mut out.text,
        Some(&mut out.source_map),
    );
    out.is_bidi_control_only = is_bidi_control_only(&out.text);
    out
}

fn is_bidi_control_only(text: &str) -> bool {
    !text.is_empty() && text.chars().all(is_bidi_control)
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

/// Return the next CSS tab stop after `current_x`.
pub fn next_tab_stop(current_x: f32, space_advance: f32, tab_size: f32, is_length_px: bool) -> f32 {
    if !current_x.is_finite() {
        return current_x;
    }
    let advance = if is_length_px {
        tab_size
    } else {
        tab_size * space_advance
    };
    if !advance.is_finite() || advance <= 0.0 {
        return current_x;
    }
    let ratio = current_x / advance;
    if !ratio.is_finite() {
        return current_x;
    }
    let stop = (ratio.floor() + 1.0) * advance;
    if stop.is_finite() && stop > current_x {
        stop
    } else {
        current_x
    }
}

/// A contiguous run of text with one resolved bidi embedding level.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BidiRun {
    pub start: u32,
    pub end: u32,
    pub level: u8,
}

impl BidiRun {
    /// Whether the run's embedding level is right-to-left.
    pub fn is_rtl(self) -> bool {
        self.level & 1 == 1
    }
}

/// Resolve UAX #9 bidi runs into a caller-owned scratch buffer.
pub fn resolve_bidi_runs_into(text: &str, base_rtl: bool, out: &mut Vec<BidiRun>) {
    resolve_bidi_runs_known_ascii(text, base_rtl, is_ascii_bytes(text.as_bytes()), out);
}

/// Resolve UAX #9 bidi runs when the caller already knows whether `text` is ASCII.
pub fn resolve_bidi_runs_known_ascii(
    text: &str,
    base_rtl: bool,
    is_ascii: bool,
    out: &mut Vec<BidiRun>,
) {
    out.clear();
    if text.is_empty() {
        return;
    }
    if !base_rtl && is_trivially_ltr_known_ascii(text, is_ascii) {
        out.push(BidiRun {
            start: 0,
            end: saturating_u32(text.len()),
            level: 0,
        });
        return;
    }
    if base_rtl && !is_ascii && is_trivially_rtl(text) {
        out.push(BidiRun {
            start: 0,
            end: saturating_u32(text.len()),
            level: 1,
        });
        return;
    }
    resolve_bidi_slow(text, base_rtl, out);
}

#[cold]
#[inline(never)]
fn resolve_bidi_slow(text: &str, base_rtl: bool, out: &mut Vec<BidiRun>) {
    let base_level = if base_rtl { Level::rtl() } else { Level::ltr() };
    let bidi = BidiInfo::new(text, Some(base_level));
    runs_from_levels_into(&bidi.levels, text.len(), out);
}

/// True when every scalar has an LTR-neutral or LTR bidi class under level 0.
#[cfg(test)]
fn is_trivially_ltr(text: &str) -> bool {
    is_trivially_ltr_known_ascii(text, is_ascii_bytes(text.as_bytes()))
}

fn is_trivially_ltr_known_ascii(text: &str, is_ascii: bool) -> bool {
    if is_ascii {
        return true;
    }
    !text.chars().any(char_may_trigger_bidi)
}

/// True when every scalar is ASCII whitespace, a strong RTL letter or layout's placeholder for
/// an atomic inline, a neutral that takes the level of such letters around it.
fn is_trivially_rtl(text: &str) -> bool {
    text.chars().all(char_is_trivial_rtl)
}

/// Conservative subset of `{R, AL, WS, B, S}`, and of the neutrals only `*`, for the base-RTL
/// single-run path.
fn char_is_trivial_rtl(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\n' | '*'
            | '\u{05D0}'..='\u{05EA}'
            | '\u{0621}'..='\u{063A}'
            | '\u{0641}'..='\u{064A}'
    )
}

/// Conservative superset of scalars whose bidi class can affect LTR resolution.
fn char_may_trigger_bidi(c: char) -> bool {
    matches!(
        c,
        '\u{0590}'..='\u{08FF}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FB1D}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFF}'
            | '\u{10800}'..='\u{10FFF}'
            | '\u{1E800}'..='\u{1EFFF}'
    )
}

/// Resolve UAX #9 bidi runs for `text` under the requested base direction.
pub fn resolve_bidi_runs(text: &str, base_rtl: bool) -> Vec<BidiRun> {
    let mut out = Vec::new();
    resolve_bidi_runs_into(text, base_rtl, &mut out);
    out
}

fn runs_from_levels_into(levels: &[Level], text_len: usize, runs: &mut Vec<BidiRun>) {
    let Some(first) = levels.first() else {
        return;
    };
    let mut run_start = 0usize;
    let mut run_level = first.number();
    for (index, level) in levels.iter().enumerate().skip(1) {
        let number = level.number();
        if number == run_level {
            continue;
        }
        runs.push(BidiRun {
            start: saturating_u32(run_start),
            end: saturating_u32(index),
            level: run_level,
        });
        run_start = index;
        run_level = number;
    }
    runs.push(BidiRun {
        start: saturating_u32(run_start),
        end: saturating_u32(text_len),
        level: run_level,
    });
}

/// Apply UAX #9 rule L1 to item levels on one visual line.
/// `byte_offsets` holds item starts (same length as `levels`) or boundaries.
pub fn apply_bidi_l1_to_line_levels(
    line_text: &str,
    base_rtl: bool,
    byte_offsets: &[usize],
    levels: &mut [u8],
) {
    let count = levels.len();
    if count == 0 {
        return;
    }
    if byte_offsets.len() == count + 1 {
        apply_l1_ranges(line_text, base_rtl, count, levels, |i| {
            Some((byte_offsets[i], byte_offsets[i + 1]))
        });
    } else if byte_offsets.len() == count {
        apply_l1_ranges(line_text, base_rtl, count, levels, |i| {
            let end = byte_offsets.get(i + 1).copied().unwrap_or(line_text.len());
            Some((byte_offsets[i], end))
        });
    }
}

/// Apply UAX #9 rule L1 using explicit byte ranges for each level item.
pub fn reset_trailing_line_ws_levels(
    text: &str,
    base_rtl: bool,
    item_ranges: &[(usize, usize)],
    levels: &mut [u8],
) {
    let count = levels.len().min(item_ranges.len());
    apply_l1_ranges(text, base_rtl, count, levels, |i| {
        item_ranges.get(i).copied()
    });
}

fn apply_l1_ranges(
    text: &str,
    base_rtl: bool,
    count: usize,
    levels: &mut [u8],
    range_at: impl Fn(usize) -> Option<(usize, usize)>,
) {
    let base_level = u8::from(base_rtl);
    let mut trailing = true;
    let mut reset_before = false;
    for i in (0..count).rev() {
        let Some((start, end)) = range_at(i) else {
            continue;
        };
        let Some(slice) = text.get(start..end) else {
            trailing = false;
            reset_before = false;
            continue;
        };
        if slice.is_empty() {
            continue;
        }
        if is_ascii_bytes(slice.as_bytes()) {
            let bytes = slice.as_bytes();
            let all_resettable = bytes.iter().all(|&b| b <= 0x20 || b == 0x7f);
            if !all_resettable {
                trailing = false;
                reset_before = bytes.first().is_some_and(|&b| ascii_l1_separator(b));
                continue;
            }
            let has_separator = bytes.iter().any(|&b| ascii_l1_separator(b));
            if trailing || reset_before || has_separator {
                levels[i] = base_level;
            }
            reset_before = reset_before || has_separator;
            continue;
        }
        let all_resettable = slice.chars().all(is_l1_resettable);
        if !all_resettable {
            trailing = false;
            reset_before = slice.chars().next().is_some_and(is_l1_separator);
            continue;
        }
        let has_separator = slice.chars().any(is_l1_separator);
        if trailing || reset_before || has_separator {
            levels[i] = base_level;
        }
        reset_before = reset_before || has_separator;
    }
}

fn ascii_l1_separator(byte: u8) -> bool {
    matches!(byte, 0x09 | 0x0a | 0x0b | 0x0d | 0x1c..=0x1f)
}

fn is_l1_resettable(ch: char) -> bool {
    let code = ch as u32;
    if code < 0x590 {
        return matches!(code, 0x0..=0x20 | 0x7f..=0x9f | 0xad);
    }
    matches!(
        bidi_class(ch),
        BidiClass::WS
            | BidiClass::B
            | BidiClass::S
            | BidiClass::BN
            | BidiClass::FSI
            | BidiClass::LRI
            | BidiClass::RLI
            | BidiClass::PDI
    )
}

fn is_l1_separator(ch: char) -> bool {
    let code = ch as u32;
    if code < 0x590 {
        return matches!(code, 0x09 | 0x0a | 0x0b | 0x0d | 0x1c..=0x1f | 0x85);
    }
    matches!(bidi_class(ch), BidiClass::B | BidiClass::S)
}

/// Reorder run indices on a line into `order` using UAX #9 rule L2.
pub fn visual_reorder_levels_into(levels: &[u8], order: &mut Vec<usize>) {
    order.clear();
    order.extend(0..levels.len());
    let Some(lowest_odd) = levels.iter().copied().filter(|level| *level & 1 == 1).min() else {
        return;
    };
    let max_level = levels.iter().copied().max().unwrap_or(lowest_odd);
    for level in (lowest_odd..=max_level).rev() {
        reverse_runs_at_or_above(order, levels, level);
    }
}

/// Reorder run indices on a line using UAX #9 rule L2.
pub fn visual_reorder_levels(levels: &[u8]) -> Vec<usize> {
    let mut order = Vec::with_capacity(levels.len());
    visual_reorder_levels_into(levels, &mut order);
    order
}

fn reverse_runs_at_or_above(order: &mut [usize], levels: &[u8], level: u8) {
    let mut start = 0;
    while start < levels.len() {
        if levels[start] < level {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < levels.len() && levels[end] >= level {
            end += 1;
        }
        order[start..end].reverse();
        start = end;
    }
}

/// CSS `word-break` behavior.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WordBreak {
    #[default]
    Normal,
    BreakAll,
    KeepAll,
}

/// CSS `overflow-wrap` behavior.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OverflowWrap {
    #[default]
    Normal,
    BreakWord,
    Anywhere,
}

/// CSS `line-break` strictness.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LineBreakStrictnessMode {
    #[default]
    Auto,
    Loose,
    Normal,
    Strict,
    Anywhere,
}

/// Line-breaking configuration for CSS `word-break`, `overflow-wrap`, `line-break` and white space.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LineBreakConfig {
    pub word_break: WordBreak,
    pub overflow_wrap: OverflowWrap,
    pub line_break: LineBreakStrictnessMode,
    pub white_space: WhiteSpaceMode,
    pub ja_zh_locale: bool,
}

/// A line break opportunity at a byte offset in the source text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BreakOpportunity {
    pub byte_offset: u32,
    pub mandatory: bool,
    pub soft_hyphen: bool,
}

impl BreakOpportunity {
    /// Build a break opportunity without soft-hyphen metadata.
    pub const fn new(byte_offset: u32, mandatory: bool) -> Self {
        Self {
            byte_offset,
            mandatory,
            soft_hyphen: false,
        }
    }
}

/// Find UAX #14 line break opportunities into a caller-owned scratch buffer.
pub fn line_break_opportunities_into(text: &str, out: &mut Vec<BreakOpportunity>) {
    line_break_opportunities_known_ascii(text, is_ascii_bytes(text.as_bytes()), out);
}

/// Find UAX #14 line breaks when the caller already knows whether `text` is ASCII.
pub fn line_break_opportunities_known_ascii(
    text: &str,
    is_ascii: bool,
    out: &mut Vec<BreakOpportunity>,
) {
    line_break_opportunities_configured(text, is_ascii, LineBreakConfig::default(), out);
}

/// Find line break opportunities using the supplied CSS line-breaking configuration.
pub fn line_break_opportunities_configured(
    text: &str,
    is_ascii: bool,
    cfg: LineBreakConfig,
    out: &mut Vec<BreakOpportunity>,
) {
    out.clear();
    if text.is_empty() {
        return;
    }
    let breaks_anywhere = cfg.word_break == WordBreak::BreakAll
        || cfg.line_break == LineBreakStrictnessMode::Anywhere;
    let estimate = if breaks_anywhere {
        text.len().saturating_add(1)
    } else {
        text.len() / 6 + 4
    };
    if out.capacity() < estimate {
        out.reserve(estimate);
    }
    if is_ascii && cfg.word_break != WordBreak::BreakAll {
        ascii_line_breaks_configured(text.as_bytes(), out);
    } else if !(is_ascii && ascii_simple_break_all(text.as_bytes(), out)) {
        let segmenter = line_segmenter_for(cfg);
        for offset in segmenter.segment_str(text) {
            if offset == 0 || offset >= text.len() {
                continue;
            }
            let mandatory = text[..offset]
                .chars()
                .next_back()
                .is_some_and(is_mandatory_line_break);
            out.push(BreakOpportunity::new(saturating_u32(offset), mandatory));
        }
        merge_breaks(out, breaks_after_hebrew_hyphens(text, segmenter));
    }
    if !is_ascii && !breaks_anywhere {
        use_ascii_breaks(text.as_bytes(), out);
    }
    if cfg.white_space == WhiteSpaceMode::BreakSpaces
        || cfg.line_break == LineBreakStrictnessMode::Anywhere
    {
        let extras = extra_break_opportunities(text, cfg);
        merge_breaks(out, extras);
    }
    if !is_ascii {
        for item in out.iter_mut() {
            item.soft_hyphen = is_soft_hyphen_boundary(text, item.byte_offset as usize);
        }
    }
}

/// The segmenter never breaks after a hyphen or a similar character that follows a Hebrew letter.
/// Browsers do: behind a real hyphen in front of another Hebrew letter, and behind the others as
/// after any letter. This asks the segmenter again with a letter that has no such rule.
fn breaks_after_hebrew_hyphens(
    text: &str,
    segmenter: LineSegmenterBorrowed<'static>,
) -> Vec<BreakOpportunity> {
    if !text.as_bytes().iter().any(|&b| b == 0xD7 || b == 0xEF) {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut follows_hebrew = false;
    let mut chars = text.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        if is_hebrew_letter(ch) {
            follows_hebrew = true;
            continue;
        }
        if is_hebrew_mark(ch) {
            continue;
        }
        let is_candidate = follows_hebrew && ch != ' ' && !ch.is_alphanumeric();
        follows_hebrew = false;
        let Some(&(offset, next)) = chars.peek() else {
            break;
        };
        if !is_candidate
            || next.is_whitespace()
            || is_mandatory_line_break(ch)
            || (is_plain_hyphen(ch) && !is_hebrew_letter(next))
        {
            continue;
        }
        let around: String = ['\u{0436}', ch, next].into_iter().collect();
        let after = '\u{0436}'.len_utf8() + ch.len_utf8();
        if segmenter.segment_str(&around).any(|at| at == after) {
            found.push(BreakOpportunity::new(saturating_u32(offset), false));
        }
    }
    found
}

fn is_hebrew_letter(ch: char) -> bool {
    matches!(ch, '\u{05D0}'..='\u{05F2}' | '\u{FB1D}' | '\u{FB1F}'..='\u{FB28}' | '\u{FB2A}'..='\u{FB4F}')
}

/// Vowel points and accents, which belong to the letter in front of them.
fn is_hebrew_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{0591}'..='\u{05BD}' | '\u{05BF}' | '\u{05C1}'..='\u{05C2}' | '\u{05C4}'..='\u{05C5}' | '\u{05C7}'
    )
}

fn is_plain_hyphen(ch: char) -> bool {
    matches!(
        ch,
        '-' | '\u{058A}' | '\u{05BE}' | '\u{2010}' | '\u{2012}' | '\u{2013}'
    )
}

fn is_soft_hyphen_boundary(text: &str, offset: usize) -> bool {
    offset >= 2
        && text
            .as_bytes()
            .get(offset - 2..offset)
            .is_some_and(|bytes| bytes == b"\xC2\xAD")
}

// The LSTM model costs about 30k instructions per Thai character. The dictionary model is
// ICU4X's faster complex-script segmenter, matches browser Thai breaking, and adds about
// 0.7 MB of baked data over the LSTM tables it replaces.
//
// Dictionaries load at run time, so segmenters are cached per dictionary generation. At most
// four registrations happen in a module's life, so the few small segmenters of an older
// generation are leaked rather than freed.
fn line_segmenter_for(cfg: LineBreakConfig) -> LineSegmenterBorrowed<'static> {
    static SEGMENTERS: [OnceLock<Vec<LineSegmenterBorrowed<'static>>>; 5] =
        [const { OnceLock::new() }; 5];
    let strictness = match cfg.line_break {
        LineBreakStrictnessMode::Auto | LineBreakStrictnessMode::Normal => {
            LineBreakStrictness::Normal
        }
        LineBreakStrictnessMode::Loose => LineBreakStrictness::Loose,
        LineBreakStrictnessMode::Strict => LineBreakStrictness::Strict,
        LineBreakStrictnessMode::Anywhere => LineBreakStrictness::Anywhere,
    };
    let word_option = if cfg.word_break == WordBreak::BreakAll {
        LineBreakWordOption::BreakAll
    } else if cfg.word_break == WordBreak::KeepAll {
        LineBreakWordOption::KeepAll
    } else {
        LineBreakWordOption::Normal
    };
    if cfg.ja_zh_locale && word_option == LineBreakWordOption::Normal {
        match strictness {
            LineBreakStrictness::Loose => return ja_zh_segmenter(LineBreakStrictness::Loose),
            LineBreakStrictness::Normal => return ja_zh_segmenter(LineBreakStrictness::Normal),
            _ => {}
        }
    }
    let strictness_index = match strictness {
        LineBreakStrictness::Loose => 0,
        LineBreakStrictness::Normal => 1,
        LineBreakStrictness::Strict => 2,
        LineBreakStrictness::Anywhere => 3,
        _ => 1,
    };
    let word_index = match word_option {
        LineBreakWordOption::Normal => 0,
        LineBreakWordOption::BreakAll => 1,
        LineBreakWordOption::KeepAll => 2,
        _ => 0,
    };
    let generation = dictionary_epoch() as usize % SEGMENTERS.len();
    let segmenters = SEGMENTERS[generation].get_or_init(|| {
        let mut built = Vec::with_capacity(12);
        for strictness in [
            LineBreakStrictness::Loose,
            LineBreakStrictness::Normal,
            LineBreakStrictness::Strict,
            LineBreakStrictness::Anywhere,
        ] {
            for word_option in [
                LineBreakWordOption::Normal,
                LineBreakWordOption::BreakAll,
                LineBreakWordOption::KeepAll,
            ] {
                let mut options = LineBreakOptions::default();
                options.strictness = Some(strictness);
                options.word_option = Some(word_option);
                built.push(line_segmenter(options));
            }
        }
        built
    });
    segmenters[strictness_index * 3 + word_index]
}

fn ja_zh_segmenter(strictness: LineBreakStrictness) -> LineSegmenterBorrowed<'static> {
    static JA_NORMAL: [OnceLock<LineSegmenterBorrowed<'static>>; 5] =
        [const { OnceLock::new() }; 5];
    static JA_LOOSE: [OnceLock<LineSegmenterBorrowed<'static>>; 5] = [const { OnceLock::new() }; 5];
    let generation = dictionary_epoch() as usize % JA_NORMAL.len();
    let cell = match strictness {
        LineBreakStrictness::Loose => &JA_LOOSE[generation],
        _ => &JA_NORMAL[generation],
    };
    *cell.get_or_init(|| {
        let mut options = LineBreakOptions::default();
        options.strictness = Some(strictness);
        options.word_option = Some(LineBreakWordOption::Normal);
        let locale = icu_locale_core::langid!("ja");
        options.content_locale = Some(&locale);
        line_segmenter(options)
    })
}

fn extra_break_opportunities(text: &str, cfg: LineBreakConfig) -> Vec<BreakOpportunity> {
    let breaks_spaces = cfg.white_space == WhiteSpaceMode::BreakSpaces;
    let anywhere = cfg.line_break == LineBreakStrictnessMode::Anywhere;
    let capacity = if anywhere {
        text.len() / 2 + 4
    } else if breaks_spaces {
        text.len() / 8 + 4
    } else {
        0
    };
    let mut extras = Vec::with_capacity(capacity);
    if cfg.white_space == WhiteSpaceMode::BreakSpaces {
        for (index, ch) in text.char_indices() {
            if !matches!(ch, ' ' | '\t') {
                continue;
            }
            let offset = index + ch.len_utf8();
            if offset < text.len() && !starts_with_newline(text, offset) {
                extras.push(BreakOpportunity::new(saturating_u32(offset), false));
            }
        }
    }
    if cfg.line_break == LineBreakStrictnessMode::Anywhere {
        for offset in grapheme_boundaries(text) {
            let end = offset as usize;
            if end == 0 || end >= text.len() {
                continue;
            }
            let prev = text[..end].chars().next_back();
            let next = text[end..].chars().next();
            if matches!(prev, Some('\r')) && matches!(next, Some('\n')) {
                continue;
            }
            if matches!(prev, Some(' ' | '\t')) || matches!(next, Some(' ' | '\t' | '\n' | '\r')) {
                continue;
            }
            let mandatory = prev.is_some_and(is_mandatory_line_break);
            extras.push(BreakOpportunity::new(offset, mandatory));
        }
    }
    extras
}

fn starts_with_newline(text: &str, offset: usize) -> bool {
    text.get(offset..)
        .and_then(|rest| rest.chars().next())
        .is_some_and(|ch| matches!(ch, '\n' | '\r'))
}

fn by_byte_offset(a: &BreakOpportunity, b: &BreakOpportunity) -> std::cmp::Ordering {
    a.byte_offset.cmp(&b.byte_offset)
}

fn merge_breaks(out: &mut Vec<BreakOpportunity>, mut extras: Vec<BreakOpportunity>) {
    if extras.is_empty() {
        return;
    }
    let compare: fn(&BreakOpportunity, &BreakOpportunity) -> std::cmp::Ordering = by_byte_offset;
    extras.sort_unstable_by(compare);
    let base_len = out.len();
    let extra_len = extras.len();
    let total = base_len + extra_len;
    out.resize(total, BreakOpportunity::new(0, false));
    let mut i = base_len;
    let mut j = extra_len;
    let mut w = total;
    while i > 0 || j > 0 {
        let base_offset = if i > 0 { out[i - 1].byte_offset } else { 0 };
        let extra_offset = if j > 0 { extras[j - 1].byte_offset } else { 0 };
        let offset = if j == 0 || (i > 0 && base_offset > extra_offset) {
            base_offset
        } else {
            extra_offset
        };
        let mut item = BreakOpportunity::new(offset, false);
        while i > 0 && out[i - 1].byte_offset == offset {
            i -= 1;
            item.mandatory |= out[i].mandatory;
            item.soft_hyphen |= out[i].soft_hyphen;
        }
        while j > 0 && extras[j - 1].byte_offset == offset {
            j -= 1;
            item.mandatory |= extras[j].mandatory;
            item.soft_hyphen |= extras[j].soft_hyphen;
        }
        w -= 1;
        out[w] = item;
    }
    if w > 0 {
        out.copy_within(w..total, 0);
    }
    out.truncate(total - w);
}

/// Byte kinds for the ASCII break table.
const BREAK_NONE: u8 = 0;
const BREAK_NEWLINE: u8 = 1;
const BREAK_CR: u8 = 2;
const BREAK_SPACE: u8 = 3;
const BREAK_HYPHEN: u8 = 4;
const BREAK_BEFORE_OPEN: u8 = 5;

/// Bytes that can start an ASCII break, so letters and digits skip the per-byte checks.
const ASCII_BREAK_KIND: [u8; 256] = {
    let mut kinds = [BREAK_NONE; 256];
    kinds[b'\n' as usize] = BREAK_NEWLINE;
    kinds[b'\r' as usize] = BREAK_CR;
    kinds[b' ' as usize] = BREAK_SPACE;
    kinds[b'\t' as usize] = BREAK_SPACE;
    kinds[b'-' as usize] = BREAK_HYPHEN;
    kinds[b'?' as usize] = BREAK_HYPHEN;
    let before_open = *b"!\"#%&)*+,.:;=>\\]|}~";
    let mut i = 0;
    while i < before_open.len() {
        kinds[before_open[i] as usize] = BREAK_BEFORE_OPEN;
        i += 1;
    }
    kinds
};

/// Whether a hyphen or question mark between two ASCII characters may break. `before` is the
/// character in front of them. This is what browsers do, and not UAX #14.
fn ascii_hyphen_question_break(before: u8, prev: u8, next: u8) -> bool {
    if prev == b'-' {
        if next.is_ascii_digit() {
            return before.is_ascii_alphanumeric();
        }
        if matches!(
            next,
            b'!' | b'$' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}'
        ) {
            return false;
        }
        return true;
    }
    !matches!(
        next,
        b'!' | b'"' | b'\'' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}'
    )
}

/// Whether a line may break at `at`, which lies between two ASCII characters.
#[inline]
fn ascii_break_at(bytes: &[u8], at: usize) -> bool {
    let prev = bytes[at - 1];
    let next = bytes[at];
    if matches!(next, b' ' | b'\t' | b'\n' | b'\r') {
        return false;
    }
    match ASCII_BREAK_KIND[prev as usize] {
        BREAK_SPACE => true,
        BREAK_HYPHEN => {
            let before = if at >= 2 { bytes[at - 2] } else { 0 };
            ascii_hyphen_question_break(before, prev, next)
        }
        BREAK_BEFORE_OPEN => matches!(next, b'(' | b'<' | b'[' | b'{'),
        _ => false,
    }
}

#[inline]
fn ascii_line_break_step(bytes: &[u8], at: usize, out: &mut Vec<BreakOpportunity>) {
    let prev = bytes[at - 1];
    let kind = ASCII_BREAK_KIND[prev as usize];
    if kind == BREAK_NONE {
        return;
    }
    let next = bytes[at];
    let offset = saturating_u32(at);
    if kind == BREAK_NEWLINE || (kind == BREAK_CR && next != b'\n') {
        out.push(BreakOpportunity::new(offset, true));
    } else if kind == BREAK_SPACE {
        if !matches!(next, b' ' | b'\t' | b'\n' | b'\r') {
            out.push(BreakOpportunity::new(offset, false));
        }
    } else if kind == BREAK_HYPHEN {
        if !matches!(next, b' ' | b'\t' | b'\n' | b'\r') {
            let before = if at >= 2 { bytes[at - 2] } else { 0 };
            if ascii_hyphen_question_break(before, prev, next) {
                out.push(BreakOpportunity::new(offset, false));
            }
        }
    } else if matches!(next, b'(' | b'<' | b'[' | b'{') {
        out.push(BreakOpportunity::new(offset, false));
    }
}

fn ascii_line_breaks_configured(bytes: &[u8], out: &mut Vec<BreakOpportunity>) {
    let len = bytes.len();
    let mut at = 1;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{u8x16_bitmask, u8x16_eq, u8x16_le, u8x16_splat, v128_or};
        let limit = u8x16_splat(0x20);
        let hyphen = u8x16_splat(b'-');
        let question = u8x16_splat(b'?');
        let open_paren = u8x16_splat(b'(');
        let open_angle = u8x16_splat(b'<');
        let open_square = u8x16_splat(b'[');
        let open_brace = u8x16_splat(b'{');
        while at + 16 <= len {
            let Ok(prev_chunk) = <&[u8; 16]>::try_from(&bytes[at - 1..at + 15]) else {
                break;
            };
            let Ok(next_chunk) = <&[u8; 16]>::try_from(&bytes[at..at + 16]) else {
                break;
            };
            let prev = load_v128(prev_chunk);
            let next = load_v128(next_chunk);
            let prev_cand = v128_or(
                u8x16_le(prev, limit),
                v128_or(u8x16_eq(prev, hyphen), u8x16_eq(prev, question)),
            );
            let next_open = v128_or(
                v128_or(u8x16_eq(next, open_paren), u8x16_eq(next, open_angle)),
                v128_or(u8x16_eq(next, open_square), u8x16_eq(next, open_brace)),
            );
            let mut cand = u32::from(u8x16_bitmask(v128_or(prev_cand, next_open)));
            while cand != 0 {
                let j = cand.trailing_zeros() as usize;
                cand &= cand - 1;
                ascii_line_break_step(bytes, at + j, out);
            }
            at += 16;
        }
    }
    while at < len {
        ascii_line_break_step(bytes, at, out);
        at += 1;
    }
}

/// Break-all breaks for ASCII letters, digits, spaces and newlines, matching
/// the ICU properties after its AL and NU remap. Returns false for other bytes.
fn ascii_simple_break_all(bytes: &[u8], out: &mut Vec<BreakOpportunity>) -> bool {
    let simple = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'\n' | b'\r');
    if !bytes.iter().all(|&b| simple(b)) {
        return false;
    }
    for at in 1..bytes.len() {
        let prev = bytes[at - 1];
        let next = bytes[at];
        if prev == b'\n' || (prev == b'\r' && next != b'\n') {
            out.push(BreakOpportunity::new(saturating_u32(at), true));
        } else if prev == b' ' && !matches!(next, b' ' | b'\n' | b'\r') {
            out.push(BreakOpportunity::new(saturating_u32(at), false));
        } else if prev != b'\r' && !matches!(next, b' ' | b'\n' | b'\r') {
            out.push(BreakOpportunity::new(saturating_u32(at), false));
        }
    }
    true
}

/// Take the breaks between ASCII characters from the table, also in a text that has others.
fn use_ascii_breaks(bytes: &[u8], out: &mut Vec<BreakOpportunity>) {
    out.retain(|item| {
        let at = item.byte_offset as usize;
        if at == 0 || at >= bytes.len() {
            return false;
        }
        if item.mandatory || !(bytes[at - 1].is_ascii() && bytes[at].is_ascii()) {
            return true;
        }
        ascii_break_at(bytes, at)
    });
}

#[cfg(test)]
fn ascii_line_breaks(bytes: &[u8], out: &mut Vec<BreakOpportunity>) {
    ascii_line_breaks_configured(bytes, out);
}

/// Find UAX #14 line break opportunities inside `text`.
pub fn line_break_opportunities(text: &str) -> Vec<BreakOpportunity> {
    let mut opportunities = Vec::with_capacity(text.len() / 6 + 4);
    line_break_opportunities_into(text, &mut opportunities);
    opportunities
}

fn is_mandatory_line_break(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Return UAX #29 grapheme cluster byte boundaries, including both ends.
pub fn grapheme_boundaries(text: &str) -> Vec<u32> {
    let mut boundaries = Vec::new();
    grapheme_boundaries_into(text, &mut boundaries);
    boundaries
}

/// Fill `out` with UAX #29 grapheme cluster byte boundaries, including both ends.
pub fn grapheme_boundaries_into(text: &str, out: &mut Vec<u32>) {
    out.clear();
    let bytes = text.as_bytes();
    if bytes.is_ascii() {
        let mut index = 0usize;
        while index < bytes.len() {
            out.push(saturating_u32(index));
            index += if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
        }
        out.push(saturating_u32(bytes.len()));
        return;
    }
    out.extend(
        UnicodeSegmentation::grapheme_indices(text, true).map(|(offset, _)| saturating_u32(offset)),
    );
    out.push(saturating_u32(text.len()));
}

/// The UAX #29 word segments of `text` with their byte offsets. White space and punctuation
/// between the words are segments too.
pub fn word_segments(text: &str) -> impl DoubleEndedIterator<Item = (usize, &str)> {
    UnicodeSegmentation::split_word_bound_indices(text)
}

/// Return the first or last UAX #29 grapheme cluster of `text`, empty for empty text.
/// Printable ASCII always splits from its like, so layout's common case skips the segmenter.
pub fn edge_grapheme(text: &str, first: bool) -> &str {
    let bytes = text.as_bytes();
    let near = if first {
        &bytes[..bytes.len().min(2)]
    } else {
        &bytes[bytes.len().saturating_sub(2)..]
    };
    if !near.is_empty() && near.iter().all(|byte| matches!(byte, b' '..=b'~')) {
        return if first {
            &text[..1]
        } else {
            &text[text.len() - 1..]
        };
    }
    let mut graphemes = UnicodeSegmentation::graphemes(text, true);
    let edge = if first {
        graphemes.next()
    } else {
        graphemes.next_back()
    };
    edge.unwrap_or("")
}

fn saturating_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Convert a UTF-8 byte offset in `text` to a UTF-16 code unit offset.
pub fn utf8_to_utf16_offset(text: &str, byte_offset: usize) -> usize {
    let mut clamped = byte_offset.min(text.len());
    while clamped > 0 && !text.is_char_boundary(clamped) {
        clamped -= 1;
    }
    // Each character has one byte that continues no other, and those of four bytes are two units.
    // Counting bytes is much faster than decoding a long text.
    let units = |&byte: &u8| usize::from(byte & 0xC0 != 0x80) + usize::from(byte >= 0xF0);
    text.as_bytes()[..clamped].iter().map(units).sum()
}

/// Convert a UTF-16 code unit offset in `text` to a UTF-8 byte offset.
pub fn utf16_to_utf8_offset(text: &str, utf16_offset: usize) -> usize {
    let mut utf16 = 0usize;
    for (byte, ch) in text.char_indices() {
        if utf16 >= utf16_offset {
            return byte;
        }
        let next = utf16 + ch.len_utf16();
        if next > utf16_offset {
            return byte;
        }
        utf16 = next;
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::{
        apply_bidi_l1_to_line_levels, ascii_line_breaks, char_is_trivial_rtl,
        char_may_trigger_bidi, collapse_whitespace, collapse_whitespace_into,
        collapse_whitespace_into_ascii_flag, find_next_collapse_point, grapheme_boundaries,
        is_ascii_bytes, is_trivially_ltr, is_trivially_rtl, line_break_opportunities,
        line_break_opportunities_configured, line_break_opportunities_known_ascii, next_tab_stop,
        reset_trailing_line_ws_levels, resolve_bidi_runs, resolve_bidi_runs_into,
        resolve_bidi_runs_known_ascii, runs_from_levels_into, scan_collapse_point,
        utf16_to_utf8_offset, utf8_to_utf16_offset, visual_reorder_levels, BidiRun,
        BreakOpportunity, LineBreakConfig, LineBreakStrictnessMode, OverflowWrap, WhiteSpaceMode,
        WordBreak,
    };
    use std::mem::size_of;
    use unicode_bidi::{bidi_class, BidiClass, BidiInfo, Level};

    fn run(start: u32, end: u32, level: u8) -> BidiRun {
        BidiRun { start, end, level }
    }

    fn br(byte_offset: u32, mandatory: bool) -> BreakOpportunity {
        BreakOpportunity::new(byte_offset, mandatory)
    }

    #[test]
    fn white_space_mode_predicates() {
        assert_eq!(WhiteSpaceMode::default(), WhiteSpaceMode::Normal);
        let cases = [
            (WhiteSpaceMode::Normal, true, false, true),
            (WhiteSpaceMode::Nowrap, true, false, false),
            (WhiteSpaceMode::Pre, false, true, false),
            (WhiteSpaceMode::PreWrap, false, true, true),
            (WhiteSpaceMode::PreLine, true, true, true),
            (WhiteSpaceMode::BreakSpaces, false, true, true),
        ];
        for (mode, collapses, preserves, wraps) in cases {
            assert_eq!(mode.collapses_spaces(), collapses, "{mode:?}");
            assert_eq!(mode.preserves_newlines(), preserves, "{mode:?}");
            assert_eq!(mode.allows_wrap(), wraps, "{mode:?}");
        }
    }

    #[test]
    fn collapse_whitespace_modes() {
        let input = "  a \t  b\r\nc  ";
        let normal = collapse_whitespace(input, WhiteSpaceMode::Normal, true);
        assert_eq!(normal.text, "a b c ");
        assert_eq!(
            collapse_whitespace(input, WhiteSpaceMode::Normal, false).text,
            " a b c "
        );
        assert_eq!(
            collapse_whitespace(input, WhiteSpaceMode::Nowrap, true).text,
            "a b c "
        );
        assert_eq!(
            collapse_whitespace(input, WhiteSpaceMode::Pre, true).text,
            "  a \t  b\nc  "
        );
        assert_eq!(
            collapse_whitespace(input, WhiteSpaceMode::PreWrap, true).text,
            "  a \t  b\nc  "
        );
        assert_eq!(
            collapse_whitespace(input, WhiteSpaceMode::PreLine, true).text,
            "a b\nc "
        );
        assert_eq!(
            collapse_whitespace(input, WhiteSpaceMode::BreakSpaces, true).text,
            "  a \t  b\nc  "
        );
    }

    #[test]
    fn form_feed_is_a_segment_break() {
        assert_eq!(
            collapse_whitespace("a\u{000C}b", WhiteSpaceMode::Normal, true).text,
            "a b"
        );
        assert_eq!(
            collapse_whitespace("a\u{000C}b", WhiteSpaceMode::PreLine, true).text,
            "a\nb"
        );
        assert_eq!(
            collapse_whitespace("a\u{000C}b", WhiteSpaceMode::Pre, true).text,
            "a\nb"
        );
        let mapped = collapse_whitespace("a\u{000C}b", WhiteSpaceMode::Pre, false);
        assert_eq!(mapped.source_map, vec![0, 1, 2]);
        let mut fast = String::new();
        let (bidi, ascii) = collapse_whitespace_into_ascii_flag(
            "a\u{000C}b",
            WhiteSpaceMode::PreLine,
            true,
            &mut fast,
        );
        assert_eq!(fast, "a\nb");
        assert!(!bidi);
        assert!(ascii);
        assert_eq!(
            find_next_collapse_point(b"ab\x0cde", 0),
            2,
            "form feed is a collapse point"
        );
    }

    #[test]
    fn line_break_normalization_and_pre_line() {
        assert_eq!(
            collapse_whitespace("a\r\n\r\nb", WhiteSpaceMode::PreLine, false).text,
            "a\n\nb"
        );
        assert_eq!(
            collapse_whitespace("a\rb", WhiteSpaceMode::Normal, false).text,
            "a b"
        );
        assert_eq!(
            collapse_whitespace("a\r\nb", WhiteSpaceMode::Pre, false).text,
            "a\nb"
        );
    }

    #[test]
    fn collapse_whitespace_into_matches_mapped_modes() {
        let modes = [
            WhiteSpaceMode::Normal,
            WhiteSpaceMode::Nowrap,
            WhiteSpaceMode::Pre,
            WhiteSpaceMode::PreWrap,
            WhiteSpaceMode::PreLine,
            WhiteSpaceMode::BreakSpaces,
        ];
        let inputs = [
            "",
            " ",
            "   ",
            "\t",
            "\t \t",
            "\n",
            "\r",
            "\r\n",
            "\n\n",
            "\r\n\r\n",
            "\u{000C}",
            "a\u{000C}b",
            "a \u{000C} b",
            "\u{000C}\u{000C}",
            "a",
            " a",
            "a ",
            " a ",
            "  a  b  ",
            "a  b",
            "a\tb",
            "a \t b",
            "a\nb",
            "a \n b",
            "a\r\nb",
            "a\rb",
            "a\r\n\r\nb",
            "a\rb\r\nc\n",
            "The quick brown fox jumps over the lazy dog",
            "The quick brown fox jumps over the lazy dog  ",
            "  The quick brown fox jumps over the lazy dog",
            "one two  three\tfour\nfive\r\nsix",
            "é",
            "é  x",
            "é x ",
            "café naïve",
            "é\t\u{a0} x",
            "a\u{a0}b",
            "a\u{2000}b",
            "a\u{a0}  \u{2000} b",
            "你好世界",
            "你好  世界",
            "你好\t世界\r\n",
            "emoji 👨‍👩‍👧 test",
            "\u{200E}\u{2066}\u{2069}",
            "\u{202E}\u{202C}",
            "a\u{200E} b",
            "\u{a0}",
            " \u{a0} ",
            "x\r",
            "\r x",
            "  \r\n  x  \r\n  ",
        ];
        for &input in &inputs {
            for mode in modes {
                for trim in [true, false] {
                    let mut out = String::new();
                    let bidi = collapse_whitespace_into(input, mode, trim, &mut out, None);
                    let expected = collapse_reference(input, mode, trim);
                    assert_eq!(out, expected, "{input:?} {mode:?} trim={trim}");
                    assert_eq!(
                        bidi,
                        !expected.is_empty() && expected.chars().all(super::is_bidi_control),
                        "{input:?} {mode:?} trim={trim}"
                    );
                }
            }
        }
    }

    fn collapse_reference(input: &str, mode: WhiteSpaceMode, trim: bool) -> String {
        if mode == WhiteSpaceMode::PreLine {
            return collapse_whitespace(input, mode, trim).text;
        }
        let mut padded = String::with_capacity(input.len() + 1);
        padded.push_str(input);
        padded.push('X');
        let mut text = collapse_whitespace(&padded, mode, trim).text;
        text.pop();
        text
    }

    #[test]
    fn source_map_tracks_collapsed_bytes() {
        let out = collapse_whitespace("  a\r\n\tb", WhiteSpaceMode::Normal, true);
        assert_eq!(out.text, "a b");
        assert_eq!(out.source_map, vec![2, 3, 6]);
        assert_eq!(out.source_map.len(), out.text.len());

        let utf8 = collapse_whitespace("é  x", WhiteSpaceMode::Normal, false);
        assert_eq!(utf8.text, "é x");
        assert_eq!(utf8.source_map, vec![0, 1, 2, 4]);

        let pre = collapse_whitespace("a\r\nb", WhiteSpaceMode::Pre, false);
        assert_eq!(pre.text, "a\nb");
        assert_eq!(pre.source_map, vec![0, 1, 3]);
    }

    #[test]
    fn bidi_control_only_detection() {
        let bidi = collapse_whitespace("\u{200E}\u{2066}\u{2069}", WhiteSpaceMode::Normal, false);
        assert_eq!(bidi.text, "\u{200E}\u{2066}\u{2069}");
        assert!(bidi.is_bidi_control_only);

        let explicit = collapse_whitespace("\u{202E}\u{202C}", WhiteSpaceMode::Pre, false);
        assert!(explicit.is_bidi_control_only);
        assert!(!collapse_whitespace("", WhiteSpaceMode::Normal, false).is_bidi_control_only);
        assert!(
            !collapse_whitespace("\u{200E} a", WhiteSpaceMode::Normal, false).is_bidi_control_only
        );
    }

    #[test]
    fn bidi_runs_ascii_fast_path() {
        assert_eq!(resolve_bidi_runs("", false), Vec::new());
        assert_eq!(resolve_bidi_runs("hello world", false), vec![run(0, 11, 0)]);
        assert_eq!(resolve_bidi_runs("hello", true), vec![run(0, 5, 2)]);
    }

    #[test]
    fn char_may_trigger_bidi_covers_every_rtl_and_control_class() {
        let mut missing = Vec::new();
        for code in 0..=0x10FFFFu32 {
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            let triggers = matches!(
                bidi_class(c),
                BidiClass::R
                    | BidiClass::AL
                    | BidiClass::AN
                    | BidiClass::RLE
                    | BidiClass::LRE
                    | BidiClass::RLO
                    | BidiClass::LRO
                    | BidiClass::RLI
                    | BidiClass::LRI
                    | BidiClass::FSI
                    | BidiClass::PDF
                    | BidiClass::PDI
            );
            if triggers && !char_may_trigger_bidi(c) {
                missing.push(c);
            }
        }
        assert!(missing.is_empty(), "uncovered scalars: {missing:?}");
    }

    #[test]
    fn char_is_trivial_rtl_stays_within_strong_rtl_and_whitespace_classes() {
        for code in 0..=0x10FFFFu32 {
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            if !char_is_trivial_rtl(c) {
                continue;
            }
            assert!(
                c == '*'
                    || matches!(
                        bidi_class(c),
                        BidiClass::R | BidiClass::AL | BidiClass::WS | BidiClass::B | BidiClass::S
                    ),
                "unexpected bidi class {:?} for {c:?}",
                bidi_class(c)
            );
        }
    }

    #[test]
    fn trivially_rtl_matches_bidi_info_runs() {
        let reference = |text: &str| {
            let bidi = BidiInfo::new(text, Some(Level::rtl()));
            let mut runs = Vec::new();
            runs_from_levels_into(&bidi.levels, text.len(), &mut runs);
            runs
        };
        let samples = [
            ("مرحبا بالعالم", true),
            ("שלום עולם", true),
            ("مرحبا שלום", true),
            ("مرحبا\nשלום", true),
            ("*שלום* עולם*\n*שלום", true),
            ("مرحبا * 123", false),
            ("مرحبا 123", false),
            ("مرحبا ١٢٣", false),
            ("مرحبا ۱۲۳", false),
            ("مرحبا hello", false),
            ("مرحبا، عالم!", false),
        ];
        for (text, trivial) in samples {
            assert_eq!(is_trivially_rtl(text), trivial, "{text:?}");
            let expected = reference(text);
            assert_eq!(resolve_bidi_runs(text, true), expected, "{text:?}");
            let mut known = Vec::new();
            resolve_bidi_runs_known_ascii(text, true, text.is_ascii(), &mut known);
            assert_eq!(known, expected, "{text:?}");
        }
        for text in ["مرحبا بالعالم", "שלום עולם", "مرحبا שלום", "مرحبا\nשלום"]
        {
            assert_eq!(
                resolve_bidi_runs(text, true),
                vec![run(0, text.len() as u32, 1)],
                "{text:?}"
            );
        }
    }

    #[test]
    fn trivially_ltr_matches_bidi_info_levels() {
        let samples = [
            "hello world",
            "123 456",
            "\u{a0}—–“”§…",
            "caf\u{e9} na\u{ef}ve",
            "你好世界",
            "emoji 👨‍👩‍👧\u{200d} test",
            "line\nbreak\n",
            "soft\u{ad}hyphen",
            "\u{2028}sep\u{2029}",
            "a\u{200e}b",
        ];
        for text in samples {
            assert!(is_trivially_ltr(text), "{text:?}");
            let bidi = BidiInfo::new(text, Some(Level::ltr()));
            assert!(
                bidi.levels.iter().all(|level| level.number() == 0),
                "{text:?}: {:?}",
                bidi.levels
            );
            let mut runs = Vec::new();
            resolve_bidi_runs_into(text, false, &mut runs);
            assert_eq!(runs, vec![run(0, text.len() as u32, 0)], "{text:?}");
        }
        for text in ["אבג", "مرحبا", "abc אבג", "\u{202e}abc", "\u{2066}abc"] {
            assert!(!is_trivially_ltr(text), "{text:?}");
        }
    }

    #[test]
    fn bidi_runs_split_mixed_scripts() {
        let runs = resolve_bidi_runs("abc אבג def", false);
        assert_eq!(runs, vec![run(0, 4, 0), run(4, 10, 1), run(10, 14, 0)]);
        assert!(!runs[0].is_rtl());
        assert!(runs[1].is_rtl());

        let arabic = resolve_bidi_runs("مرحبا", false);
        assert_eq!(arabic, vec![run(0, 10, 1)]);
    }

    #[test]
    fn visual_reorder_levels_l2() {
        assert_eq!(visual_reorder_levels(&[]), Vec::<usize>::new());
        assert_eq!(visual_reorder_levels(&[0, 0]), vec![0, 1]);
        assert_eq!(visual_reorder_levels(&[0, 1, 0]), vec![0, 1, 2]);
        assert_eq!(visual_reorder_levels(&[1, 2, 1]), vec![2, 1, 0]);
        assert_eq!(visual_reorder_levels(&[0, 1, 2, 1, 0]), vec![0, 3, 2, 1, 4]);

        let runs = resolve_bidi_runs("אבג abc דה", true);
        let levels: Vec<u8> = runs.iter().map(|run| run.level).collect();
        assert_eq!(levels, vec![1, 2, 1]);
        assert_eq!(visual_reorder_levels(&levels), vec![2, 1, 0]);
    }

    #[test]
    fn tab_stop_character_and_length() {
        assert_eq!(next_tab_stop(0.0, 10.0, 4.0, false), 40.0);
        assert_eq!(next_tab_stop(40.0, 10.0, 4.0, false), 80.0);
        assert_eq!(next_tab_stop(41.0, 10.0, 4.0, false), 80.0);
        assert_eq!(next_tab_stop(0.0, 10.0, 40.0, true), 40.0);
        assert_eq!(next_tab_stop(40.0, 10.0, 40.0, true), 80.0);
        assert_eq!(next_tab_stop(12.5, 10.0, 40.0, true), 40.0);
    }

    #[test]
    fn tab_stop_zero_and_tiny_sizes() {
        assert_eq!(next_tab_stop(5.0, 10.0, 0.0, false), 5.0);
        assert_eq!(next_tab_stop(5.0, 10.0, 0.0, true), 5.0);
        assert_eq!(next_tab_stop(5.0, 0.0, 4.0, false), 5.0);
        assert_eq!(next_tab_stop(0.0, 10.0, 1e-30, true), 1e-30);
        assert!(next_tab_stop(5.0, 10.0, 1e-30, false).is_finite());
        assert!(next_tab_stop(5.0, 10.0, 1e-30, true).is_finite());
        assert!(next_tab_stop(5.0, 10.0, 1e-6, true).is_finite());
    }

    #[test]
    fn line_break_opportunities_uax14() {
        assert_eq!(line_break_opportunities(""), Vec::new());
        assert_eq!(line_break_opportunities("a"), Vec::new());
        assert_eq!(line_break_opportunities("hello world"), vec![br(6, false)]);
        let cjk = line_break_opportunities("你好世界");
        assert_eq!(
            cjk.iter().map(|item| item.byte_offset).collect::<Vec<_>>(),
            vec![3, 6, 9]
        );
        assert!(cjk.iter().all(|item| !item.mandatory));
        assert_eq!(line_break_opportunities("hello-world"), vec![br(6, false)]);
        assert_eq!(line_break_opportunities("one\ntwo"), vec![br(4, true)]);
        assert_eq!(
            line_break_opportunities("a\u{2028}b\u{2029}c"),
            vec![br(4, true), br(8, true)]
        );
    }

    fn scalar_collapse_point(bytes: &[u8], start: usize) -> usize {
        let len = bytes.len();
        let mut k = start;
        while k < len {
            let b = bytes[k];
            if matches!(b, b'\t' | b'\n' | b'\r' | 0x0c) {
                return k;
            }
            let next_is_space = k + 1 == len
                || matches!(bytes[k + 1], b' ' | b'\t' | b'\n' | b'\r' | 0x0c);
            if b == b' ' && next_is_space {
                return k;
            }
            k += 1;
        }
        len
    }

    #[test]
    fn scanner_helpers_match_scalar_reference_at_boundaries() {
        let lengths = [0usize, 1, 7, 8, 9, 15, 16, 17, 23, 24, 25, 31, 32, 33];
        for len in lengths {
            let mut bytes = vec![b'a'; len];
            for start in 0..=len {
                assert_eq!(
                    find_next_collapse_point(&bytes, start),
                    scalar_collapse_point(&bytes, start),
                    "collapse len={len} start={start}"
                );
            }
            for pos in 0..len {
                for &needle in b" \t\n\r\x0c" {
                    bytes[pos] = needle;
                    for start in 0..=len {
                        assert_eq!(
                            find_next_collapse_point(&bytes, start),
                            scalar_collapse_point(&bytes, start),
                            "collapse len={len} pos={pos} start={start}"
                        );
                    }
                    bytes[pos] = b'a';
                }
            }
        }
    }

    #[test]
    fn scan_collapse_point_matches_scalar_at_every_offset() {
        let pairs: &[&[u8]] = &[
            b" ", b"  ", b" \n", b" \t", b" \r", b"\t", b"\n", b"\r", b"\x0c", b" \x0c",
        ];
        for offset in 0..34usize {
            for pair in pairs {
                let mut bytes = vec![b'a'; 40];
                bytes[offset..offset + pair.len()].copy_from_slice(pair);
                for start in 0..=offset + pair.len() {
                    assert_eq!(
                        scan_collapse_point(&bytes, start),
                        scalar_collapse_point(&bytes, start),
                        "offset={offset} pair={pair:?} start={start}"
                    );
                }
            }
        }
        for len in 0..=33usize {
            let mut trailing = vec![b'a'; len];
            if len > 0 {
                trailing[len - 1] = b' ';
            }
            for start in 0..=len {
                assert_eq!(
                    scan_collapse_point(&trailing, start),
                    scalar_collapse_point(&trailing, start),
                    "trailing len={len} start={start}"
                );
            }
        }
        for offset in 0..34usize {
            let mut bytes = vec![b'a'; 34];
            bytes[offset] = 0xC3;
            for start in 0..=bytes.len() {
                assert_eq!(
                    scan_collapse_point(&bytes, start),
                    scalar_collapse_point(&bytes, start),
                    "non-ascii offset={offset} start={start}"
                );
            }
        }
    }

    #[test]
    fn ascii_scan_matches_reference_at_every_offset() {
        assert!(is_ascii_bytes(b""));
        assert!(is_ascii_bytes(b"hello world, ascii only"));
        assert!(!is_ascii_bytes(b"caf\xC3\xA9"));
        for len in 0..=33usize {
            let bytes = vec![b'a'; len];
            assert!(is_ascii_bytes(&bytes), "len={len}");
            for offset in 0..=len {
                let mut with = bytes.clone();
                with.insert(offset, 0xC3);
                assert!(!is_ascii_bytes(&with), "len={len} offset={offset}");
            }
            for offset in 0..len {
                let mut with = bytes.clone();
                with[offset] = 0x80;
                assert!(!is_ascii_bytes(&with), "len={len} offset={offset}");
            }
        }
        for offset in 0..34usize {
            let mut input = "a".repeat(40);
            input.insert(offset, 'é');
            let mut out = String::new();
            let (_, ascii) = collapse_whitespace_into_ascii_flag(
                &input,
                WhiteSpaceMode::Normal,
                false,
                &mut out,
            );
            assert!(!ascii, "offset={offset}");
            assert_eq!(out, input, "offset={offset}");
        }
    }

    #[test]
    fn collapse_point_ignores_lone_space_before_punctuation() {
        for pattern in [" !", " !!!", " a!"] {
            for len in [8usize, 16, 17, 24, 32, 33] {
                for pos in 0..=len {
                    let mut bytes = vec![b'a'; len + pattern.len()];
                    bytes[pos..pos + pattern.len()].copy_from_slice(pattern.as_bytes());
                    for start in 0..=bytes.len() {
                        assert_eq!(
                            find_next_collapse_point(&bytes, start),
                            scalar_collapse_point(&bytes, start),
                            "len={len} pattern={pattern:?} pos={pos} start={start}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn collapse_point_matches_scalar_across_chunk_boundaries() {
        let pairs = ["  ", " \t", " \n", " \r", "\r\n", " \x0c", "\x0c"];
        for len in [16usize, 17, 24, 32, 33, 48] {
            for pair in pairs {
                for pos in 0..=len {
                    let mut bytes = vec![b'a'; len + pair.len()];
                    bytes[pos..pos + pair.len()].copy_from_slice(pair.as_bytes());
                    assert_eq!(
                        find_next_collapse_point(&bytes, 0),
                        scalar_collapse_point(&bytes, 0),
                        "len={len} pair={pair:?} pos={pos}"
                    );
                    if pos > 0 {
                        let start = pos - 1;
                        assert_eq!(
                            find_next_collapse_point(&bytes, start),
                            scalar_collapse_point(&bytes, start),
                            "len={len} pair={pair:?} pos={pos} start={start}"
                        );
                    }
                }
            }
            let mut trailing = vec![b'a'; len];
            trailing[len - 1] = b' ';
            assert_eq!(
                find_next_collapse_point(&trailing, 0),
                scalar_collapse_point(&trailing, 0),
                "trailing len={len}"
            );
        }
    }

    fn naive_collapse_reference(input: &str, mode: WhiteSpaceMode, trim: bool) -> String {
        let mut out = String::new();
        let mut pending = false;
        let mut suppress_line_start = false;
        let mut chars = input.chars().peekable();
        while let Some(ch) = chars.next() {
            let ch = if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                '\n'
            } else if ch == '\u{000C}' {
                '\n'
            } else {
                ch
            };
            if ch == '\n' && mode.preserves_newlines() {
                pending = false;
                out.push('\n');
                suppress_line_start = true;
                continue;
            }
            if matches!(ch, ' ' | '\t' | '\n') {
                if !suppress_line_start {
                    pending = true;
                }
                continue;
            }
            suppress_line_start = false;
            if pending && !(trim && out.is_empty()) {
                out.push(' ');
            }
            pending = false;
            out.push(ch);
        }
        if pending && !(trim && out.is_empty()) {
            out.push(' ');
        }
        out
    }

    fn assert_collapse_matches_naive(input: &str, mode: WhiteSpaceMode, trim: bool) {
        let expected = naive_collapse_reference(input, mode, trim);
        let mut out = String::new();
        collapse_whitespace_into(input, mode, trim, &mut out, None);
        assert_eq!(out, expected, "input={input:?} mode={mode:?} trim={trim}");
        let mapped = if mode == WhiteSpaceMode::PreLine {
            collapse_whitespace(input, mode, trim).text
        } else {
            let mut padded = String::with_capacity(input.len() + 1);
            padded.push_str(input);
            padded.push('X');
            let mut mapped = collapse_whitespace(&padded, mode, trim).text;
            mapped.pop();
            mapped
        };
        assert_eq!(
            mapped, expected,
            "mapped input={input:?} mode={mode:?} trim={trim}"
        );
    }

    #[test]
    fn collapse_no_map_matches_naive_reference_across_chunk_boundaries() {
        let modes = [
            WhiteSpaceMode::Normal,
            WhiteSpaceMode::Nowrap,
            WhiteSpaceMode::PreLine,
        ];
        let fixed_inputs = [
            "",
            " ",
            "   ",
            "a",
            " a",
            "a ",
            "  a  b  ",
            "a  b",
            "a\tb",
            "a \t b",
            "a\nb",
            "a \n b",
            "a\r\nb",
            "a\rb",
            "a\r\n\r\nb",
            "\u{e9}",
            "\u{e9}  x",
            "caf\u{e9} na\u{ef}ve",
            "\u{4f60}\u{597d}  \u{4e16}\u{754c}",
            "emoji \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} test",
            "The quick brown fox jumps over the lazy dog while the calm river carries \
             boats past green hills and sunny fields.",
        ];
        let long_clean = fixed_inputs[fixed_inputs.len() - 1];
        assert!(long_clean.len() > 100);
        assert_eq!(
            find_next_collapse_point(long_clean.as_bytes(), 0),
            long_clean.len()
        );
        let gaps = ["  ", " \t", " \n", " \r", "\r\n", "\t\t", " \t ", " \x0c", "\x0c"];
        for mode in modes {
            for trim in [true, false] {
                for &input in &fixed_inputs {
                    assert_collapse_matches_naive(input, mode, trim);
                }
                for pos in 0..=40 {
                    for gap in gaps {
                        let input = format!("{}{}{}", "a".repeat(pos), gap, "b".repeat(40));
                        assert_collapse_matches_naive(&input, mode, trim);
                    }
                    let utf8 = format!("{}{}{}", "\u{e9}".repeat(pos), "  ", "b".repeat(20));
                    assert_collapse_matches_naive(&utf8, mode, trim);
                }
                let spaced_utf8 = " \u{4f60}\u{597d} \t \u{4e16}\u{754c} ";
                for &input in &[" ", "  ", " a ", "\u{e9}  x ", spaced_utf8] {
                    assert_collapse_matches_naive(input, mode, trim);
                }
            }
        }
    }

    #[test]
    fn collapse_and_ascii_breaks_match_scalar_reference_at_boundaries() {
        let pattern = "a b\tc\nd\r\n  e-(f<g+h.i,j:k;l=m>n?o[p\\q]r|s}t~u  v-&w->x-<y-|z-<";
        assert!(pattern.len() > 33);
        let modes = [
            WhiteSpaceMode::Normal,
            WhiteSpaceMode::Nowrap,
            WhiteSpaceMode::Pre,
            WhiteSpaceMode::PreWrap,
            WhiteSpaceMode::PreLine,
            WhiteSpaceMode::BreakSpaces,
        ];
        for end in 0..=pattern.len() {
            let input = &pattern[..end];
            for mode in modes {
                for trim in [true, false] {
                    let mut out = String::new();
                    let bidi = collapse_whitespace_into(input, mode, trim, &mut out, None);
                    let expected = collapse_reference(input, mode, trim);
                    assert_eq!(out, expected, "{input:?} {mode:?} trim={trim}");
                    assert_eq!(bidi, is_bidi_only(&expected));
                    let mut flag_out = String::new();
                    let (flag_bidi, is_ascii) =
                        collapse_whitespace_into_ascii_flag(input, mode, trim, &mut flag_out);
                    assert_eq!(flag_out, expected);
                    assert_eq!(flag_bidi, is_bidi_only(&expected));
                    assert_eq!(is_ascii, expected.is_ascii());
                }
            }
            let expected_breaks = scalar_ascii_line_breaks(input.as_bytes());
            let mut breaks = Vec::new();
            ascii_line_breaks(input.as_bytes(), &mut breaks);
            assert_eq!(breaks, expected_breaks, "{input:?}");
            assert_eq!(
                line_break_opportunities(input),
                expected_breaks,
                "{input:?}"
            );
        }
        for input in ["", "a", "a ", "a-", "a-b", "a  b", "a\tb", "a\nb", "  \t\n"] {
            assert_eq!(
                line_break_opportunities(input),
                scalar_ascii_line_breaks(input.as_bytes())
            );
        }
        let lengths = [0usize, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33];
        for len in lengths {
            for pos in 0..len {
                for &needle in b" \t\n\r-?([{<" {
                    let mut bytes = vec![b'a'; len];
                    bytes[pos] = needle;
                    let input = std::str::from_utf8(&bytes).expect("ascii probe");
                    let expected_breaks = scalar_ascii_line_breaks(&bytes);
                    let mut breaks = Vec::new();
                    ascii_line_breaks(&bytes, &mut breaks);
                    assert_eq!(breaks, expected_breaks, "{input:?}");
                    let mut out = String::new();
                    collapse_whitespace_into(input, WhiteSpaceMode::Normal, true, &mut out, None);
                    let expected = collapse_reference(input, WhiteSpaceMode::Normal, true);
                    assert_eq!(out, expected, "{input:?}");
                }
            }
        }
        for input in ["\u{e9} x", "\u{4f60}\u{597d}  \u{4e16}\u{754c}", "\u{a0}"] {
            let mut out = String::new();
            let (flag_bidi, is_ascii) =
                collapse_whitespace_into_ascii_flag(input, WhiteSpaceMode::Normal, true, &mut out);
            assert_eq!(out, collapse_reference(input, WhiteSpaceMode::Normal, true));
            assert_eq!(flag_bidi, is_bidi_only(&out));
            assert!(!is_ascii, "{input:?}");
        }
    }

    fn is_bidi_only(text: &str) -> bool {
        !text.is_empty() && text.chars().all(super::is_bidi_control)
    }

    /// The browser ASCII break rule as a plain loop over byte pairs, independent of the table,
    /// SIMD scan and step helpers the engine uses.
    fn scalar_ascii_line_breaks(bytes: &[u8]) -> Vec<BreakOpportunity> {
        let mut out = Vec::new();
        for at in 1..bytes.len() {
            let prev = bytes[at - 1];
            let next = bytes[at];
            let offset = at as u32;
            if prev == b'\n' || (prev == b'\r' && next != b'\n') {
                out.push(BreakOpportunity::new(offset, true));
                continue;
            }
            let next_is_space = matches!(next, b' ' | b'\t' | b'\n' | b'\r');
            if prev == b' ' || prev == b'\t' {
                if !next_is_space {
                    out.push(BreakOpportunity::new(offset, false));
                }
                continue;
            }
            if next_is_space {
                continue;
            }
            if prev == b'-' {
                let before = if at >= 2 { bytes[at - 2] } else { 0 };
                let allowed = if next.is_ascii_digit() {
                    before.is_ascii_alphanumeric()
                } else {
                    !matches!(
                        next,
                        b'!' | b'$' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}'
                    )
                };
                if allowed {
                    out.push(BreakOpportunity::new(offset, false));
                }
                continue;
            }
            if prev == b'?' {
                if !matches!(
                    next,
                    b'!' | b'"'
                        | b'\''
                        | b')'
                        | b','
                        | b'.'
                        | b'/'
                        | b':'
                        | b';'
                        | b'?'
                        | b']'
                        | b'}'
                ) {
                    out.push(BreakOpportunity::new(offset, false));
                }
                continue;
            }
            let before_open = matches!(
                prev,
                b'!' | b'"'
                    | b'#'
                    | b'%'
                    | b'&'
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b'.'
                    | b':'
                    | b';'
                    | b'='
                    | b'>'
                    | b'\\'
                    | b']'
                    | b'|'
                    | b'}'
                    | b'~'
            );
            if before_open && matches!(next, b'(' | b'<' | b'[' | b'{') {
                out.push(BreakOpportunity::new(offset, false));
            }
        }
        out
    }

    #[test]
    fn known_ascii_variants_match_auto_detection() {
        let samples = [
            "",
            "hello world",
            "a\tb\nc-d",
            "你好世界",
            "abc אבג",
            "emoji 👨‍👩‍👧 test",
        ];
        for text in samples {
            let is_ascii = text.is_ascii();
            let flags: &[bool] = if is_ascii { &[true, false] } else { &[false] };
            for base_rtl in [false, true] {
                let expected = resolve_bidi_runs(text, base_rtl);
                for &flag in flags {
                    let mut runs = Vec::new();
                    resolve_bidi_runs_known_ascii(text, base_rtl, flag, &mut runs);
                    assert_eq!(runs, expected, "{text:?} base_rtl={base_rtl} flag={flag}");
                }
            }
            let expected_breaks = line_break_opportunities(text);
            for &flag in flags {
                let mut breaks = Vec::new();
                line_break_opportunities_known_ascii(text, flag, &mut breaks);
                assert_eq!(breaks, expected_breaks, "{text:?} flag={flag}");
            }
        }
    }

    #[test]
    fn grapheme_boundaries_uax29() {
        assert_eq!(grapheme_boundaries(""), vec![0]);
        assert_eq!(grapheme_boundaries("abc"), vec![0, 1, 2, 3]);
        assert_eq!(grapheme_boundaries("a\r\nb"), vec![0, 1, 3, 4]);
        assert_eq!(grapheme_boundaries("a\u{0301}b"), vec![0, 3, 4]);
        let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        assert_eq!(grapheme_boundaries(family), vec![0, 25]);
        assert_eq!(
            grapheme_boundaries("👨\u{200D}👩\u{200D}👧\u{200D}👦x"),
            vec![0, 25, 26]
        );
    }

    #[test]
    fn edge_grapheme_returns_whole_clusters() {
        use super::edge_grapheme;
        let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        let text = format!("{family}ae\u{0301}");
        assert_eq!(edge_grapheme(&text, true), family);
        assert_eq!(edge_grapheme(&text, false), "e\u{0301}");
        assert_eq!(edge_grapheme("ab", true), "a");
        assert_eq!(edge_grapheme("ab", false), "b");
        assert_eq!(edge_grapheme("a", false), "a");
        assert_eq!(edge_grapheme("e\u{0301}", true), "e\u{0301}");
        assert_eq!(edge_grapheme("", true), "");
    }

    #[test]
    fn pre_line_collapses_spaces_adjacent_to_newlines() {
        let cases = [
            ("a \n b", "a\nb"),
            ("a\n b", "a\nb"),
            ("a \nb", "a\nb"),
            ("  a  \n  b  ", "a\nb "),
        ];
        for (input, expected) in cases {
            let mapped = collapse_whitespace(input, WhiteSpaceMode::PreLine, true);
            assert_eq!(mapped.text, expected, "mapped {input:?}");
            let mut fast = String::new();
            collapse_whitespace_into_ascii_flag(input, WhiteSpaceMode::PreLine, true, &mut fast);
            assert_eq!(fast, expected, "fast {input:?}");
        }
        let prewrap = collapse_whitespace("a \n b", WhiteSpaceMode::PreWrap, true);
        assert_eq!(prewrap.text, "a \n b");
        let mut prewrap_fast = String::new();
        collapse_whitespace_into_ascii_flag(
            "a \n b",
            WhiteSpaceMode::PreWrap,
            true,
            &mut prewrap_fast,
        );
        assert_eq!(prewrap_fast, "a \n b");
    }

    #[test]
    fn pre_line_preserves_trailing_space_for_inline_continuation() {
        let mapped = collapse_whitespace("a ", WhiteSpaceMode::PreLine, true);
        assert_eq!(mapped.text, "a ");
        let mut fast = String::new();
        collapse_whitespace_into_ascii_flag("a ", WhiteSpaceMode::PreLine, true, &mut fast);
        assert_eq!(fast, "a ");
        assert_eq!(
            collapse_whitespace("a \n", WhiteSpaceMode::PreLine, true).text,
            "a\n"
        );
        let mut fast_newline = String::new();
        collapse_whitespace_into_ascii_flag(
            "a \n",
            WhiteSpaceMode::PreLine,
            true,
            &mut fast_newline,
        );
        assert_eq!(fast_newline, "a\n");
        let mut out = String::from("X");
        collapse_whitespace_into(" a", WhiteSpaceMode::PreLine, true, &mut out, None);
        assert_eq!(out, "Xa");
    }

    #[test]
    fn ascii_question_and_hyphen_break_rules() {
        assert_eq!(line_break_opportunities("What?!"), Vec::new());
        assert_eq!(line_break_opportunities("aaa?)"), Vec::new());
        assert_eq!(line_break_opportunities("aaa?."), Vec::new());
        assert_eq!(line_break_opportunities("aaa?/"), Vec::new());
        assert_eq!(line_break_opportunities("aaa?\""), Vec::new());
        assert_eq!(line_break_opportunities("aaa?b"), vec![br(4, false)]);
        assert_eq!(line_break_opportunities("aaa-("), vec![br(4, false)]);
        assert_eq!(line_break_opportunities("aaa-["), vec![br(4, false)]);
        assert_eq!(line_break_opportunities("aaa-+"), vec![br(4, false)]);
        assert_eq!(line_break_opportunities("aaa-\""), vec![br(4, false)]);
        assert_eq!(line_break_opportunities("aaa-)"), Vec::new());
        assert_eq!(line_break_opportunities("aaa-,"), Vec::new());
    }

    #[test]
    fn ascii_hyphen_and_opening_punctuation_break_rules() {
        let hyphen_cases = [
            "aaa->bbb",
            "aaa-<bbb",
            "aaa-&bbb",
            "aaa-|bbb",
            "aaa-%bbb",
            "aaa-#bbb",
            "aaa-@bbb",
            "aaa-_bbb",
            "aaa-~bbb",
            "aaa-`bbb",
            "aaa-\\bbb",
            "aaa-^bbb",
        ];
        for text in hyphen_cases {
            assert_eq!(
                line_break_opportunities(text),
                scalar_ascii_line_breaks(text.as_bytes()),
                "{text:?}"
            );
        }
        let opening_cases = [
            "aaa=(bbb",
            "aaa+(bbb",
            "aaa.(bbb",
            "aaa,(bbb",
            "aaa:(bbb",
            "aaa!(bbb",
            "aaa!<bbb",
            "aaa![bbb",
            "aaa!{bbb",
            "aaa)(bbb",
            "aaa*(bbb",
            "aaa;(bbb",
            "aaa>(bbb",
            "aaa](bbb",
            "aaa}(bbb",
            "aaa~(bbb",
            "aaa\\(bbb",
            "aaa|(bbb",
            "aaa-(bbb",
            "aaa?<bbb",
            "aaa?[bbb",
        ];
        for text in opening_cases {
            assert_eq!(
                line_break_opportunities(text),
                scalar_ascii_line_breaks(text.as_bytes()),
                "{text:?}"
            );
        }
        assert_eq!(line_break_opportunities("aaa?.(bbb"), vec![br(5, false)]);
        for text in [
            "aaa=bbb", "aaa/(bbb", "aaa_(bbb", "aaa(bbb", "aaa((bbb", "aaa/<bbb",
        ] {
            assert_eq!(
                line_break_opportunities(text),
                scalar_ascii_line_breaks(text.as_bytes()),
                "{text:?}"
            );
        }
    }

    #[test]
    fn ascii_opening_punctuation_breaks_match_scalar_across_chunk_boundaries() {
        let pairs = [
            "=(", "+(", ".(", ",(", ":(", ";(", "!(", ")(", "*(", ">(", "](", "}(", "~(", "\\(",
            "|(", "?<", "?[", "->", "-<", "-&", "-|", "-(", "~[", "&{", "<{", "/(",
        ];
        for len in [16usize, 17, 24, 32, 33] {
            for pair in pairs {
                for pos in 0..=len {
                    let mut bytes = vec![b'a'; len + pair.len()];
                    bytes[pos..pos + pair.len()].copy_from_slice(pair.as_bytes());
                    let input = std::str::from_utf8(&bytes).expect("ascii");
                    let expected = scalar_ascii_line_breaks(&bytes);
                    let mut breaks = Vec::new();
                    ascii_line_breaks(&bytes, &mut breaks);
                    assert_eq!(breaks, expected, "{input:?}");
                    assert_eq!(line_break_opportunities(input), expected, "{input:?}");
                }
            }
        }
    }

    #[test]
    fn ja_zh_locale_allows_wave_dash_and_middle_dot_breaks() {
        for strictness in [
            LineBreakStrictnessMode::Normal,
            LineBreakStrictnessMode::Loose,
        ] {
            let cfg = LineBreakConfig {
                line_break: strictness,
                ja_zh_locale: true,
                ..LineBreakConfig::default()
            };
            let mut breaks = Vec::new();
            line_break_opportunities_configured(
                "\u{3042}\u{301c}\u{3044}",
                false,
                cfg,
                &mut breaks,
            );
            assert!(
                breaks.iter().any(|item| item.byte_offset == 3),
                "{strictness:?} wave dash breaks={breaks:?}"
            );
        }
        let loose = LineBreakConfig {
            line_break: LineBreakStrictnessMode::Loose,
            ja_zh_locale: true,
            ..LineBreakConfig::default()
        };
        let mut breaks = Vec::new();
        line_break_opportunities_configured("\u{3042}\u{30fb}\u{3044}", false, loose, &mut breaks);
        assert!(
            breaks.iter().any(|item| item.byte_offset == 3),
            "loose middle dot breaks={breaks:?}"
        );
    }

    #[test]
    fn configured_ascii_line_breaks_cover_hyphens_questions_and_cr() {
        assert_eq!(line_break_opportunities("aaa-111"), vec![br(4, false)]);
        assert_eq!(
            line_break_opportunities("aaa--bbb"),
            vec![br(4, false), br(5, false)]
        );
        assert_eq!(line_break_opportunities("aaa?bbb"), vec![br(4, false)]);
        assert_eq!(line_break_opportunities("a\rb"), vec![br(2, true)]);
        let mut breaks = Vec::new();
        let cfg = LineBreakConfig {
            white_space: WhiteSpaceMode::BreakSpaces,
            ..LineBreakConfig::default()
        };
        line_break_opportunities_configured("a  b", true, cfg, &mut breaks);
        assert_eq!(breaks, vec![br(2, false), br(3, false)]);
    }

    #[test]
    fn configured_cjk_strictness_word_break_and_overflow_wrap() {
        assert_eq!(line_break_opportunities("あぁ"), vec![br(3, false)]);
        let strict = LineBreakConfig {
            line_break: LineBreakStrictnessMode::Strict,
            ..LineBreakConfig::default()
        };
        let mut breaks = Vec::new();
        line_break_opportunities_configured("あぁ", false, strict, &mut breaks);
        assert!(breaks.is_empty(), "strict breaks: {breaks:?}");

        let break_all = LineBreakConfig {
            word_break: WordBreak::BreakAll,
            ..LineBreakConfig::default()
        };
        line_break_opportunities_configured("aaaaabbbbb", true, break_all, &mut breaks);
        assert_eq!(
            breaks,
            (1..10).map(|offset| br(offset, false)).collect::<Vec<_>>()
        );
        let anywhere = LineBreakConfig {
            overflow_wrap: OverflowWrap::Anywhere,
            ..LineBreakConfig::default()
        };
        line_break_opportunities_configured("aaaaabbbbb", true, anywhere, &mut breaks);
        assert!(breaks.is_empty(), "anywhere breaks: {breaks:?}");
        line_break_opportunities_configured("ab-cd", true, anywhere, &mut breaks);
        assert_eq!(breaks, vec![br(3, false)]);

        let keep_all = LineBreakConfig {
            word_break: WordBreak::KeepAll,
            ..LineBreakConfig::default()
        };
        line_break_opportunities_configured("你好世界", false, keep_all, &mut breaks);
        assert!(breaks.is_empty(), "keep-all breaks: {breaks:?}");
    }

    #[test]
    fn break_all_respects_punctuation_and_keeps_letters_breakable() {
        let break_all = LineBreakConfig {
            word_break: WordBreak::BreakAll,
            ..LineBreakConfig::default()
        };
        let breaks = |text: &str| {
            let mut out = Vec::new();
            line_break_opportunities_configured(text, text.is_ascii(), break_all, &mut out);
            out
        };
        assert_eq!(breaks("a!b"), vec![br(2, false)]);
        assert_eq!(breaks("(a)"), Vec::new());
        assert_eq!(breaks("abc"), vec![br(1, false), br(2, false)]);
    }

    #[test]
    fn quote_before_opening_punctuation_allows_break() {
        for text in ["aa\"(bb", "aa\"[bb", "aa\"{bb", "aa\"<bb"] {
            assert_eq!(
                line_break_opportunities(text),
                scalar_ascii_line_breaks(text.as_bytes()),
                "{text:?}"
            );
        }
    }

    #[test]
    fn hyphen_before_digit_requires_alphanumeric_context() {
        assert_eq!(line_break_opportunities("-9"), Vec::new());
        assert_eq!(line_break_opportunities("(-9)"), Vec::new());
        assert_eq!(line_break_opportunities("a -9"), vec![br(2, false)]);
        assert_eq!(line_break_opportunities("a1-9"), vec![br(3, false)]);
        assert_eq!(
            line_break_opportunities("2024-01-15"),
            vec![br(5, false), br(8, false)]
        );
        assert_eq!(line_break_opportunities("a|b/c!d}e+f"), Vec::new());
    }

    #[test]
    fn hyphens_after_hebrew_letters_break_like_in_browsers() {
        let breaks_after_sign = |sign: char, next: &str| {
            let text = format!("\u{05D0}\u{05D1}{sign}{next}");
            let at = super::saturating_u32(4 + sign.len_utf8());
            line_break_opportunities(&text)
                .iter()
                .any(|item| item.byte_offset == at)
        };
        for sign in ['-', '\u{05BE}', '\u{2010}', '\u{2013}'] {
            assert!(breaks_after_sign(sign, "\u{05D3}\u{05D4}"), "{sign:?}");
            assert!(!breaks_after_sign(sign, "12"), "{sign:?}");
            assert!(!breaks_after_sign(sign, "\u{0436}\u{0436}"), "{sign:?}");
        }
        for sign in ['\u{00AD}', '\u{2003}'] {
            for next in ["\u{05D3}\u{05D4}", "ab", "12", "\u{0436}\u{0436}"] {
                assert!(breaks_after_sign(sign, next), "{sign:?} {next}");
            }
        }
        assert!(!breaks_after_sign('/', "\u{05D3}\u{05D4}"));
        assert!(!breaks_after_sign('.', "\u{05D3}\u{05D4}"));
        let marked = line_break_opportunities("\u{05D0}\u{05BC}-\u{05D3}");
        assert_eq!(marked, vec![br(5, false)]);
        let soft = line_break_opportunities("\u{05D0}\u{00AD}\u{05D3}");
        assert!(soft
            .iter()
            .any(|item| item.byte_offset == 4 && item.soft_hyphen));
    }

    #[test]
    fn soft_hyphen_marks_following_break_opportunity() {
        assert!(size_of::<BreakOpportunity>() <= 8);
        let text = "aaa\u{00AD}bbb";
        let breaks = line_break_opportunities(text);
        let after_shy = breaks
            .iter()
            .find(|item| item.byte_offset == 5)
            .expect("break after soft hyphen");
        assert!(after_shy.soft_hyphen);
        assert!(!after_shy.mandatory);
        let normal = line_break_opportunities("aaa bbb");
        assert!(!normal.is_empty());
        assert!(normal.iter().all(|item| !item.soft_hyphen));
        assert_eq!(normal, vec![br(4, false)]);
    }

    #[test]
    fn bidi_l1_resets_rtl_trailing_spaces_to_paragraph_level() {
        let text = "مرحبا hello   ";
        let ranges = [(0, 10), (10, 11), (11, 16), (16, 19)];
        let mut levels = vec![1u8, 2, 2, 2];
        reset_trailing_line_ws_levels(text, true, &ranges, &mut levels);
        assert_eq!(levels, vec![1, 2, 2, 1]);
        let boundaries = [0usize, 10, 11, 16, 19];
        let mut boundary_levels = vec![1u8, 2, 2, 2];
        apply_bidi_l1_to_line_levels(text, true, &boundaries, &mut boundary_levels);
        assert_eq!(boundary_levels, levels);
        let starts = [0usize, 10, 11, 16];
        let mut start_levels = vec![1u8, 2, 2, 2];
        apply_bidi_l1_to_line_levels(text, true, &starts, &mut start_levels);
        assert_eq!(start_levels, levels);
    }

    #[test]
    fn bidi_l1_resets_ltr_trailing_spaces_to_paragraph_level() {
        let text = "hello مرحبا   ";
        let ranges = [(0, 5), (5, 6), (6, 16), (16, 19)];
        let mut levels = vec![0u8, 1, 1, 1];
        reset_trailing_line_ws_levels(text, false, &ranges, &mut levels);
        assert_eq!(levels, vec![0, 1, 1, 0]);
    }

    #[test]
    fn bidi_l1_keeps_interior_spaces_and_resets_separators() {
        let text = "hello world";
        let ranges = [(0, 5), (5, 6), (6, 11)];
        let mut levels = vec![2u8, 2, 2];
        reset_trailing_line_ws_levels(text, true, &ranges, &mut levels);
        assert_eq!(levels, vec![2, 2, 2]);
        let text = "ab \tcd\nef";
        let ranges = [(0, 2), (2, 3), (3, 4), (4, 6), (6, 7), (7, 9)];
        let mut levels = vec![2u8, 2, 2, 2, 2, 2];
        reset_trailing_line_ws_levels(text, true, &ranges, &mut levels);
        assert_eq!(levels, vec![2, 1, 1, 2, 1, 2]);
    }

    #[test]
    fn utf8_and_utf16_offsets_round_trip() {
        let text = "a\u{e9}\u{1f600}b";
        assert_eq!(utf8_to_utf16_offset(text, 0), 0);
        assert_eq!(utf8_to_utf16_offset(text, 1), 1);
        assert_eq!(utf8_to_utf16_offset(text, 3), 2);
        assert_eq!(utf8_to_utf16_offset(text, 7), 4);
        assert_eq!(utf8_to_utf16_offset(text, 8), 5);
        assert_eq!(utf8_to_utf16_offset(text, 100), 5);
        assert_eq!(utf8_to_utf16_offset(text, 2), 1);
        assert_eq!(utf16_to_utf8_offset(text, 0), 0);
        assert_eq!(utf16_to_utf8_offset(text, 1), 1);
        assert_eq!(utf16_to_utf8_offset(text, 2), 3);
        assert_eq!(utf16_to_utf8_offset(text, 3), 3);
        assert_eq!(utf16_to_utf8_offset(text, 4), 7);
        assert_eq!(utf16_to_utf8_offset(text, 5), 8);
        assert_eq!(utf16_to_utf8_offset(text, 99), 8);
        for (byte, _) in text.char_indices() {
            let utf16 = utf8_to_utf16_offset(text, byte);
            assert_eq!(utf16_to_utf8_offset(text, utf16), byte);
        }
    }
}
