// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Text 3 whitespace, UAX #9 bidi runs, UAX #14 line breaks and UAX #29 graphemes.

use std::iter::Peekable;
use std::str::CharIndices;
use std::sync::OnceLock;

use icu_segmenter::options::LineBreakOptions;
use icu_segmenter::{LineSegmenter, LineSegmenterBorrowed};
use unicode_bidi::{BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation;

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
    if let Some(map) = out_map {
        let mut tmp = CollapsedText {
            text: std::mem::take(out_text),
            source_map: std::mem::take(map),
            is_bidi_control_only: false,
        };
        if mode.collapses_spaces() {
            collapse_spaces(input, mode, trim_leading_space, &mut tmp);
        } else {
            preserve_whitespace(input, &mut tmp);
        }
        *out_text = tmp.text;
        *map = tmp.source_map;
        return is_bidi_control_only(&out_text[start_len..]);
    }
    collapse_no_map(input, mode, trim_leading_space, out_text);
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
    collapse_no_map(input, mode, trim_leading_space, out_text);
    let slice = &out_text[start_len..];
    if slice.is_ascii() {
        (false, true)
    } else {
        (is_bidi_control_only(slice), false)
    }
}

fn collapse_no_map(input: &str, mode: WhiteSpaceMode, trim_leading_space: bool, out: &mut String) {
    out.reserve(input.len());
    if !mode.collapses_spaces() {
        copy_preserving_newlines(input, out);
        return;
    }
    if mode.preserves_newlines() {
        collapse_preserving_newlines(input, trim_leading_space, out);
        return;
    }
    collapse_single_line(input, trim_leading_space, out);
}

fn copy_preserving_newlines(input: &str, out: &mut String) {
    let bytes = input.as_bytes();
    let mut run_start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\r' {
            i += 1;
            continue;
        }
        out.push_str(&input[run_start..i]);
        out.push('\n');
        if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            i += 2;
        } else {
            i += 1;
        }
        run_start = i;
    }
    out.push_str(&input[run_start..]);
}

fn collapse_single_line(input: &str, trim_leading_space: bool, out: &mut String) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len && is_ascii_whitespace_byte(bytes[i]) {
        i += 1;
    }
    if i > 0 && !trim_leading_space {
        out.push(' ');
    }
    while i < len {
        let run_start = i;
        i = find_next_collapse_point(bytes, i);
        out.push_str(&input[run_start..i]);
        if i == len {
            break;
        }
        while i < len && is_ascii_whitespace_byte(bytes[i]) {
            i += 1;
        }
        out.push(' ');
    }
}

fn collapse_preserving_newlines(input: &str, trim_leading_space: bool, out: &mut String) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let start_len = out.len();
    let mut pending = false;
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if b == b'\r' || b == b'\n' {
            if b == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
                i += 1;
            }
            flush_pending_space_text(out, start_len, trim_leading_space, &mut pending);
            out.push('\n');
            i += 1;
            continue;
        }
        if b == b' ' || b == b'\t' {
            pending = true;
            i += 1;
            continue;
        }
        flush_pending_space_text(out, start_len, trim_leading_space, &mut pending);
        let run_start = i;
        i = find_next_collapse_point(bytes, i);
        out.push_str(&input[run_start..i]);
    }
    flush_pending_space_text(out, start_len, trim_leading_space, &mut pending);
}

fn flush_pending_space_text(
    out: &mut String,
    start_len: usize,
    trim_leading_space: bool,
    pending: &mut bool,
) {
    if !*pending {
        return;
    }
    *pending = false;
    if !(trim_leading_space && out.len() == start_len) {
        out.push(' ');
    }
}

#[inline]
fn is_ascii_whitespace_byte(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

#[inline]
fn find_next_ascii_break_byte(bytes: &[u8], start: usize) -> usize {
    find_next_of_four::<b' ', b'\t', b'\n', b'-'>(bytes, start)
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
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{u64x2, u8x16_bitmask, u8x16_eq, u8x16_splat, v128_or};
        let tab = u8x16_splat(b'\t');
        let newline = u8x16_splat(b'\n');
        let carriage = u8x16_splat(b'\r');
        let space = u8x16_splat(b' ');
        let mut offset = 0usize;
        while offset + 16 <= rest.len() {
            let chunk = &rest[offset..offset + 16];
            let low = u64::from_le_bytes(chunk[..8].try_into().unwrap());
            let high = u64::from_le_bytes(chunk[8..].try_into().unwrap());
            let value = u64x2(low, high);
            let ctrl = v128_or(
                u8x16_eq(value, tab),
                v128_or(u8x16_eq(value, newline), u8x16_eq(value, carriage)),
            );
            let ctrl_bits = u32::from(u8x16_bitmask(ctrl));
            let sp_bits = u32::from(u8x16_bitmask(u8x16_eq(value, space)));
            let bad_sp = sp_bits & ((sp_bits << 1) | u32::from(prev_was_space));
            if ctrl_bits != 0 || bad_sp != 0 {
                let scan_start = offset.saturating_sub(usize::from(prev_was_space));
                return scan_collapse_point(bytes, start + scan_start);
            }
            prev_was_space = (sp_bits & (1 << 15)) != 0;
            offset += 16;
        }
        let tail_start = offset.saturating_sub(usize::from(prev_was_space));
        return scan_collapse_point(bytes, start + tail_start);
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        const LOW_BITS: u64 = 0x0101_0101_0101_0101;
        const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
        let has_byte = |word: u64, byte: u8| -> u64 {
            let x = word ^ (u64::from(byte) * LOW_BITS);
            x.wrapping_sub(LOW_BITS) & !x & HIGH_BITS
        };
        let mut offset = 0usize;
        while offset + 8 <= rest.len() {
            let word = u64::from_le_bytes(rest[offset..offset + 8].try_into().unwrap());
            let ctrl = has_byte(word, b'\t') | has_byte(word, b'\n') | has_byte(word, b'\r');
            let sp = has_byte(word, b' ');
            let carry = if prev_was_space { 0x80u64 } else { 0 };
            let double_sp = sp & ((sp << 8) | carry);
            if (ctrl | double_sp) != 0 {
                let scan_start = offset.saturating_sub(usize::from(prev_was_space));
                return scan_collapse_point(bytes, start + scan_start);
            }
            prev_was_space = (sp & (0x80u64 << 56)) != 0;
            offset += 8;
        }
        let tail_start = offset.saturating_sub(usize::from(prev_was_space));
        scan_collapse_point(bytes, start + tail_start)
    }
}

#[inline]
fn scan_collapse_point(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    let mut k = start;
    while k < len {
        let b = bytes[k];
        if b == b'\t' || b == b'\n' || b == b'\r' {
            return k;
        }
        if b == b' ' && (k + 1 == len || is_ascii_whitespace_byte(bytes[k + 1])) {
            return k;
        }
        k += 1;
    }
    len
}

#[inline]
fn find_next_of_four<const N0: u8, const N1: u8, const N2: u8, const N3: u8>(
    bytes: &[u8],
    start: usize,
) -> usize {
    let len = bytes.len();
    if start >= len {
        return len;
    }
    let rest = &bytes[start..];
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{u64x2, u8x16_bitmask, u8x16_eq, u8x16_splat, v128_or};
        let mut offset = 0usize;
        for chunk in rest.chunks_exact(16) {
            let low = u64::from_le_bytes(chunk[..8].try_into().unwrap());
            let high = u64::from_le_bytes(chunk[8..].try_into().unwrap());
            let value = u64x2(low, high);
            let mask = u8x16_eq(value, u8x16_splat(N0));
            let mask = v128_or(mask, u8x16_eq(value, u8x16_splat(N1)));
            let mask = v128_or(mask, u8x16_eq(value, u8x16_splat(N2)));
            let mask = v128_or(mask, u8x16_eq(value, u8x16_splat(N3)));
            let bits = u8x16_bitmask(mask);
            if bits != 0 {
                return start + offset + bits.trailing_zeros() as usize;
            }
            offset += 16;
        }
        let mut pos = start + offset;
        while pos < len {
            let b = bytes[pos];
            if b == N0 || b == N1 || b == N2 || b == N3 {
                return pos;
            }
            pos += 1;
        }
        len
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        const LOW_BITS: u64 = 0x0101_0101_0101_0101;
        const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
        let s0 = u64::from(N0) * LOW_BITS;
        let s1 = u64::from(N1) * LOW_BITS;
        let s2 = u64::from(N2) * LOW_BITS;
        let s3 = u64::from(N3) * LOW_BITS;
        let zero_mask = |word: u64| word.wrapping_sub(LOW_BITS) & !word & HIGH_BITS;
        let mut offset = 0usize;
        for chunk in rest.chunks_exact(8) {
            let word = u64::from_le_bytes(chunk.try_into().unwrap());
            let mask = zero_mask(word ^ s0)
                | zero_mask(word ^ s1)
                | zero_mask(word ^ s2)
                | zero_mask(word ^ s3);
            if mask != 0 {
                return start + offset + (mask.trailing_zeros() / 8) as usize;
            }
            offset += 8;
        }
        let mut pos = start + offset;
        while pos < len {
            let b = bytes[pos];
            if b == N0 || b == N1 || b == N2 || b == N3 {
                return pos;
            }
            pos += 1;
        }
        len
    }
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
    if mode.collapses_spaces() {
        collapse_spaces(input, mode, trim_leading_space, &mut out);
    } else {
        preserve_whitespace(input, &mut out);
    }
    out.is_bidi_control_only = is_bidi_control_only(&out.text);
    out
}

fn preserve_whitespace(input: &str, out: &mut CollapsedText) {
    let mut chars = input.char_indices().peekable();
    while let Some((offset, ch)) = next_normalized_char(&mut chars) {
        push_mapped(out, ch, offset);
    }
}

fn collapse_spaces(
    input: &str,
    mode: WhiteSpaceMode,
    trim_leading_space: bool,
    out: &mut CollapsedText,
) {
    let mut chars = input.char_indices().peekable();
    let mut pending_space = None;
    while let Some((offset, ch)) = next_normalized_char(&mut chars) {
        if ch == '\n' && mode.preserves_newlines() {
            flush_pending_space(out, &mut pending_space, trim_leading_space);
            push_mapped(out, '\n', offset);
            continue;
        }
        if is_collapsible_space(ch) {
            pending_space.get_or_insert(offset);
            continue;
        }
        flush_pending_space(out, &mut pending_space, trim_leading_space);
        push_mapped(out, ch, offset);
    }
}

fn flush_pending_space(
    out: &mut CollapsedText,
    pending_space: &mut Option<usize>,
    trim_leading_space: bool,
) {
    let Some(offset) = pending_space.take() else {
        return;
    };
    if trim_leading_space && out.text.is_empty() {
        return;
    }
    push_mapped(out, ' ', offset);
}

fn next_normalized_char(chars: &mut Peekable<CharIndices<'_>>) -> Option<(usize, char)> {
    let (offset, ch) = chars.next()?;
    if ch != '\r' {
        return Some((offset, ch));
    }
    if let Some(&(_, '\n')) = chars.peek() {
        chars.next();
    }
    Some((offset, '\n'))
}

fn is_collapsible_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n')
}

fn push_mapped(out: &mut CollapsedText, ch: char, source_offset: usize) {
    let start = out.text.len();
    out.text.push(ch);
    let end = out.text.len();
    out.source_map.extend(
        (start..end).map(|byte| saturating_u32(source_offset.saturating_add(byte - start))),
    );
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
    resolve_bidi_runs_known_ascii(text, base_rtl, text.is_ascii(), out);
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
    let base_level = if base_rtl { Level::rtl() } else { Level::ltr() };
    let bidi = BidiInfo::new(text, Some(base_level));
    runs_from_levels_into(&bidi.levels, text.len(), out);
}

/// True when every scalar has an LTR-neutral or LTR bidi class under level 0.
#[cfg(test)]
fn is_trivially_ltr(text: &str) -> bool {
    is_trivially_ltr_known_ascii(text, text.is_ascii())
}

fn is_trivially_ltr_known_ascii(text: &str, is_ascii: bool) -> bool {
    if is_ascii {
        return true;
    }
    !text.chars().any(char_may_trigger_bidi)
}

/// True when every scalar is ASCII whitespace or a strong RTL letter.
fn is_trivially_rtl(text: &str) -> bool {
    text.chars().all(char_is_trivial_rtl)
}

/// Conservative subset of `{R, AL, WS, B, S}` for the base-RTL single-run path.
fn char_is_trivial_rtl(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\n'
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
            | '\u{FB1D}'..='\u{FEFF}'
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

/// A line break opportunity at a byte offset in the source text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BreakOpportunity {
    pub byte_offset: u32,
    pub mandatory: bool,
}

/// Find UAX #14 line break opportunities into a caller-owned scratch buffer.
pub fn line_break_opportunities_into(text: &str, out: &mut Vec<BreakOpportunity>) {
    line_break_opportunities_known_ascii(text, text.is_ascii(), out);
}

/// Find UAX #14 line breaks when the caller already knows whether `text` is ASCII.
pub fn line_break_opportunities_known_ascii(
    text: &str,
    is_ascii: bool,
    out: &mut Vec<BreakOpportunity>,
) {
    out.clear();
    if text.is_empty() {
        return;
    }
    if is_ascii {
        ascii_line_breaks(text.as_bytes(), out);
        return;
    }
    static SEGMENTER: OnceLock<LineSegmenterBorrowed<'static>> = OnceLock::new();
    let segmenter = SEGMENTER.get_or_init(|| LineSegmenter::new_auto(LineBreakOptions::default()));
    for offset in segmenter.segment_str(text) {
        if offset == 0 || offset >= text.len() {
            continue;
        }
        let mandatory = text[..offset]
            .chars()
            .next_back()
            .is_some_and(is_mandatory_line_break);
        out.push(BreakOpportunity {
            byte_offset: saturating_u32(offset),
            mandatory,
        });
    }
}

fn ascii_line_breaks(bytes: &[u8], out: &mut Vec<BreakOpportunity>) {
    let len = bytes.len();
    let mut i = find_next_ascii_break_byte(bytes, 0);
    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            if i + 1 < len {
                out.push(BreakOpportunity {
                    byte_offset: saturating_u32(i + 1),
                    mandatory: true,
                });
            }
            i += 1;
        } else if b == b' ' || b == b'\t' {
            while i + 1 < len && (bytes[i + 1] == b' ' || bytes[i + 1] == b'\t') {
                i += 1;
            }
            if i + 1 < len && bytes[i + 1] != b'\n' {
                out.push(BreakOpportunity {
                    byte_offset: saturating_u32(i + 1),
                    mandatory: false,
                });
            }
            i += 1;
        } else {
            if i + 1 < len && bytes[i + 1].is_ascii_alphabetic() {
                out.push(BreakOpportunity {
                    byte_offset: saturating_u32(i + 1),
                    mandatory: false,
                });
            }
            i += 1;
        }
        i = find_next_ascii_break_byte(bytes, i);
    }
}

/// Find UAX #14 line break opportunities inside `text`.
pub fn line_break_opportunities(text: &str) -> Vec<BreakOpportunity> {
    let mut opportunities = Vec::new();
    line_break_opportunities_into(text, &mut opportunities);
    opportunities
}

fn is_mandatory_line_break(ch: char) -> bool {
    matches!(ch, '\n' | '\u{2028}' | '\u{2029}')
}

/// Return UAX #29 grapheme cluster byte boundaries, including both ends.
pub fn grapheme_boundaries(text: &str) -> Vec<u32> {
    let mut boundaries: Vec<u32> = UnicodeSegmentation::grapheme_indices(text, true)
        .map(|(offset, _)| saturating_u32(offset))
        .collect();
    boundaries.push(saturating_u32(text.len()));
    boundaries
}

fn saturating_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::{
        ascii_line_breaks, char_is_trivial_rtl, char_may_trigger_bidi, collapse_whitespace,
        collapse_whitespace_into, collapse_whitespace_into_ascii_flag, find_next_ascii_break_byte,
        find_next_collapse_point, grapheme_boundaries, is_trivially_ltr, is_trivially_rtl,
        line_break_opportunities, line_break_opportunities_known_ascii, next_tab_stop,
        resolve_bidi_runs, resolve_bidi_runs_into, resolve_bidi_runs_known_ascii,
        runs_from_levels_into, visual_reorder_levels, BidiRun, BreakOpportunity, WhiteSpaceMode,
    };
    use unicode_bidi::{bidi_class, BidiClass, BidiInfo, Level};

    fn run(start: u32, end: u32, level: u8) -> BidiRun {
        BidiRun { start, end, level }
    }

    fn br(byte_offset: u32, mandatory: bool) -> BreakOpportunity {
        BreakOpportunity {
            byte_offset,
            mandatory,
        }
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
        assert_eq!(normal.text, "a b c");
        assert_eq!(
            collapse_whitespace(input, WhiteSpaceMode::Normal, false).text,
            " a b c"
        );
        assert_eq!(
            collapse_whitespace(input, WhiteSpaceMode::Nowrap, true).text,
            "a b c"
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
            "a b\nc"
        );
        assert_eq!(
            collapse_whitespace(input, WhiteSpaceMode::BreakSpaces, true).text,
            "  a \t  b\nc  "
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
                matches!(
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

    fn scalar_find_next(bytes: &[u8], start: usize, needles: &[u8]) -> usize {
        if start >= bytes.len() {
            return bytes.len();
        }
        for (index, &byte) in bytes.iter().enumerate().skip(start) {
            if needles.contains(&byte) {
                return index;
            }
        }
        bytes.len()
    }

    fn scalar_collapse_point(bytes: &[u8], start: usize) -> usize {
        let len = bytes.len();
        let mut k = start;
        while k < len {
            let b = bytes[k];
            if matches!(b, b'\t' | b'\n' | b'\r') {
                return k;
            }
            if b == b' ' && (k + 1 == len || matches!(bytes[k + 1], b' ' | b'\t' | b'\n' | b'\r')) {
                return k;
            }
            k += 1;
        }
        len
    }

    #[test]
    fn scanner_helpers_match_scalar_reference_at_boundaries() {
        let lengths = [0usize, 1, 7, 8, 9, 15, 16, 17, 23, 24, 25, 31, 32, 33];
        let brk = *b" \t\n-";
        for len in lengths {
            let mut bytes = vec![b'a'; len];
            for start in 0..=len {
                assert_eq!(
                    find_next_collapse_point(&bytes, start),
                    scalar_collapse_point(&bytes, start),
                    "collapse len={len} start={start}"
                );
                assert_eq!(
                    find_next_ascii_break_byte(&bytes, start),
                    scalar_find_next(&bytes, start, &brk),
                    "break len={len} start={start}"
                );
            }
            for pos in 0..len {
                for &needle in b" \t\n\r-" {
                    bytes[pos] = needle;
                    for start in 0..=len {
                        assert_eq!(
                            find_next_collapse_point(&bytes, start),
                            scalar_collapse_point(&bytes, start),
                            "collapse len={len} pos={pos} start={start}"
                        );
                        assert_eq!(
                            find_next_ascii_break_byte(&bytes, start),
                            scalar_find_next(&bytes, start, &brk),
                            "break len={len} pos={pos} start={start}"
                        );
                    }
                    bytes[pos] = b'a';
                }
            }
        }
    }

    #[test]
    fn collapse_point_matches_scalar_across_chunk_boundaries() {
        let pairs = ["  ", " \t", " \n", " \r", "\r\n"];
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
        let mut chars = input.chars().peekable();
        while let Some(ch) = chars.next() {
            let ch = if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                '\n'
            } else {
                ch
            };
            if ch == '\n' && mode.preserves_newlines() {
                if pending && !(trim && out.is_empty()) {
                    out.push(' ');
                }
                pending = false;
                out.push('\n');
                continue;
            }
            if matches!(ch, ' ' | '\t' | '\n') {
                pending = true;
                continue;
            }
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
        let mut padded = String::with_capacity(input.len() + 1);
        padded.push_str(input);
        padded.push('X');
        let mut mapped = collapse_whitespace(&padded, mode, trim).text;
        mapped.pop();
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
        let gaps = ["  ", " \t", " \n", " \r", "\r\n", "\t\t", " \t "];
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
        let pattern = "a b\tc\nd\r\n  e- f  g-h i \t j\nklmno pqrst";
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
                for &needle in b" \t\n\r-" {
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

    fn scalar_ascii_line_breaks(bytes: &[u8]) -> Vec<BreakOpportunity> {
        let len = bytes.len();
        let mut out = Vec::new();
        let mut i = 0;
        while i < len {
            let b = bytes[i];
            if b == b'\n' {
                if i + 1 < len {
                    out.push(br((i + 1) as u32, true));
                }
                i += 1;
                continue;
            }
            if b == b' ' || b == b'\t' {
                while i + 1 < len && (bytes[i + 1] == b' ' || bytes[i + 1] == b'\t') {
                    i += 1;
                }
                if i + 1 < len && bytes[i + 1] != b'\n' {
                    out.push(br((i + 1) as u32, false));
                }
                i += 1;
                continue;
            }
            if b == b'-' && i + 1 < len && bytes[i + 1].is_ascii_alphabetic() {
                out.push(br((i + 1) as u32, false));
            }
            i += 1;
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
        assert_eq!(grapheme_boundaries("a\u{0301}b"), vec![0, 3, 4]);
        let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        assert_eq!(grapheme_boundaries(family), vec![0, 25]);
        assert_eq!(
            grapheme_boundaries("👨\u{200D}👩\u{200D}👧\u{200D}👦x"),
            vec![0, 25, 26]
        );
    }
}
