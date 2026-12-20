// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Text 3 whitespace, UAX #9 bidi runs, UAX #14 line breaks and UAX #29 graphemes.

use std::iter::Peekable;
use std::str::CharIndices;

use icu_segmenter::options::LineBreakOptions;
use icu_segmenter::LineSegmenter;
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
    if input.is_ascii() {
        collapse_ascii_no_map(input.as_bytes(), mode, trim_leading_space, out_text);
        return false;
    }
    collapse_unicode_no_map(input, mode, trim_leading_space, out_text);
    is_bidi_control_only(&out_text[start_len..])
}

fn collapse_ascii_no_map(
    bytes: &[u8],
    mode: WhiteSpaceMode,
    trim_leading_space: bool,
    out: &mut String,
) {
    let start_len = out.len();
    out.reserve(bytes.len());
    if !mode.collapses_spaces() {
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\r' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 1;
                }
                out.push('\n');
            } else {
                out.push(b as char);
            }
            i += 1;
        }
        return;
    }
    let preserve_nl = mode.preserves_newlines();
    let mut pending = false;
    let mut i = 0;
    while i < bytes.len() {
        let mut b = bytes[i];
        if b == b'\r' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 1;
            }
            b = b'\n';
        }
        if b == b'\n' && preserve_nl {
            if pending && !(trim_leading_space && out.len() == start_len) {
                out.push(' ');
            }
            pending = false;
            out.push('\n');
        } else if matches!(b, b' ' | b'\t' | b'\n') {
            pending = true;
        } else {
            if pending && !(trim_leading_space && out.len() == start_len) {
                out.push(' ');
            }
            pending = false;
            out.push(b as char);
        }
        i += 1;
    }
    if pending && !(trim_leading_space && out.len() == start_len) {
        out.push(' ');
    }
}

fn collapse_unicode_no_map(
    input: &str,
    mode: WhiteSpaceMode,
    trim_leading_space: bool,
    out: &mut String,
) {
    let start_len = out.len();
    out.reserve(input.len());
    let mut chars = input.char_indices().peekable();
    if !mode.collapses_spaces() {
        while let Some((_, ch)) = next_normalized_char(&mut chars) {
            out.push(ch);
        }
        return;
    }
    let preserve_nl = mode.preserves_newlines();
    let mut pending = false;
    while let Some((_, ch)) = next_normalized_char(&mut chars) {
        if ch == '\n' && preserve_nl {
            if pending && !(trim_leading_space && out.len() == start_len) {
                out.push(' ');
            }
            pending = false;
            out.push('\n');
        } else if is_collapsible_space(ch) {
            pending = true;
        } else {
            if pending && !(trim_leading_space && out.len() == start_len) {
                out.push(' ');
            }
            pending = false;
            out.push(ch);
        }
    }
    if pending && !(trim_leading_space && out.len() == start_len) {
        out.push(' ');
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
    out.clear();
    if text.is_empty() {
        return;
    }
    if text.is_ascii() && !base_rtl {
        out.push(BidiRun {
            start: 0,
            end: saturating_u32(text.len()),
            level: 0,
        });
        return;
    }
    let base_level = if base_rtl { Level::rtl() } else { Level::ltr() };
    let bidi = BidiInfo::new(text, Some(base_level));
    runs_from_levels_into(&bidi.levels, text.len(), out);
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
    out.clear();
    if text.is_empty() {
        return;
    }
    if text.is_ascii() {
        ascii_line_breaks(text.as_bytes(), out);
        return;
    }
    thread_local! {
        static SEGMENTER: icu_segmenter::LineSegmenterBorrowed<'static> =
            LineSegmenter::new_auto(LineBreakOptions::default());
    }
    SEGMENTER.with(|segmenter| {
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
    });
}

fn ascii_line_breaks(bytes: &[u8], out: &mut Vec<BreakOpportunity>) {
    let len = bytes.len();
    let mut i = 0;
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
            continue;
        }
        if b == b' ' || b == b'\t' {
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
            continue;
        }
        if b == b'-' && i + 1 < len && bytes[i + 1].is_ascii_alphabetic() {
            out.push(BreakOpportunity {
                byte_offset: saturating_u32(i + 1),
                mandatory: false,
            });
        }
        i += 1;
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
        collapse_whitespace, grapheme_boundaries, line_break_opportunities, next_tab_stop,
        resolve_bidi_runs, visual_reorder_levels, BidiRun, BreakOpportunity, WhiteSpaceMode,
    };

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
