// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Streaming font-demand and event-handler detection for `DocScanner`.

use serde::Serialize;

/// Mirrors `SourceFontScan` from `@kitesurf/jsrpc-types/page-script`.
#[derive(Default, Serialize)]
pub(crate) struct ScanFonts {
    pub outline: bool,
    pub symbols: bool,
    pub symbols2: bool,
    pub math: bool,
    pub emoji: bool,
    pub cjk: bool,
    #[serde(rename = "cjkRegions")]
    pub cjk_regions: Vec<&'static str>,
    pub mono: bool,
    pub serif: bool,
    pub scripts: Vec<&'static str>,
    #[serde(rename = "namedRefs")]
    pub named_refs: bool,
}

/// Script face tags in registration order, matching `SCRIPT_RANGES` in `source-scan.ts`.
pub(crate) const SCRIPT_TAGS: [&str; 20] = [
    "Latn", "Arab", "Hebr", "Deva", "Thai", "Beng", "Taml", "Ethi", "Guru", "Gujr", "Knda", "Mlym",
    "Telu", "Sinh", "Mymr", "Khmr", "Laoo", "Geor", "Armn", "Hang",
];

#[derive(Default)]
pub(crate) struct FontScanState {
    pub seen_canvas: bool,
    pub seen_svg: bool,
    pub seen_text: bool,
    pub symbols: bool,
    pub symbols2: bool,
    pub math: bool,
    pub emoji: bool,
    pub cjk: bool,
    pub cjk_jp: bool,
    pub cjk_tc: bool,
    pub mono: bool,
    pub serif: bool,
    pub scripts_mask: u32,
    pub event_handler_attributes: bool,
    /// Buffered tail held back until the next chunk or EOF so word boundaries never split.
    serif_tail: String,
    serif_scanned_prefix: bool,
    /// Trailing ASCII slice kept across `<style>` character tokens for mono hints.
    style_tail: String,
}

const SERIF_LOOKBEHIND: usize = 16;
const SERIF_LOOKAHEAD: usize = 32;
// Extra 8-byte cushion absorbs UTF-8 char-boundary rounding in floor_char_boundary/keep_tail.
const SERIF_TAIL_BYTES: usize = SERIF_LOOKBEHIND + SERIF_LOOKAHEAD + 8;
const STYLE_TAIL_BYTES: usize = 16;

impl FontScanState {
    pub(crate) fn into_scan_fonts(self) -> ScanFonts {
        let mut cjk_regions = Vec::new();
        if self.cjk_jp {
            cjk_regions.push("JP");
        }
        if self.cjk_tc {
            cjk_regions.push("TC");
        }
        let mut scripts = Vec::new();
        if self.scripts_mask != 0 {
            for (idx, &tag) in SCRIPT_TAGS.iter().enumerate() {
                if (self.scripts_mask & (1u32 << idx)) != 0 {
                    scripts.push(tag);
                }
            }
        }
        let symbols = self.symbols;
        ScanFonts {
            outline: self.seen_canvas || (self.seen_svg && self.seen_text),
            symbols,
            symbols2: symbols && self.symbols2,
            math: symbols && self.math,
            emoji: self.emoji,
            cjk: self.cjk,
            cjk_regions,
            mono: self.mono,
            serif: self.serif,
            scripts,
            // html5ever decodes all HTML5 named references into text and attribute tokens.
            named_refs: false,
        }
    }

    pub(crate) fn scan_text(&mut self, text: &str) {
        if text.is_ascii() {
            return;
        }
        for ch in text.chars() {
            let cp = ch as u32;
            if cp < 0x0530 {
                continue;
            }
            self.record_codepoint(cp);
        }
    }

    #[inline]
    fn record_codepoint(&mut self, cp: u32) {
        if (0x1F000..=0x1FFFF).contains(&cp) {
            self.emoji = true;
            return;
        }
        if (0x2100..=0x2BFF).contains(&cp) {
            self.symbols = true;
            if !self.symbols2 && is_symbols2_exclusive(cp) {
                self.symbols2 = true;
            }
            if !self.math && is_math_exclusive(cp) {
                self.math = true;
            }
            if !self.emoji && is_emoji_bmp(cp) {
                self.emoji = true;
            }
            return;
        }
        if cp == 0xFE0F {
            self.emoji = true;
            return;
        }
        if is_cjk(cp) {
            self.cjk = true;
        }
        if !self.cjk_jp && is_kana(cp) {
            self.cjk_jp = true;
        }
        self.scripts_mask |= script_mask(cp);
    }

    pub(crate) fn scan_style_chunk(&mut self, text: &str) {
        if self.mono {
            return;
        }
        if !self.style_tail.is_empty() {
            let mut combined = String::with_capacity(self.style_tail.len() + text.len().min(32));
            combined.push_str(&self.style_tail);
            combined.push_str(floor_prefix(text, 32));
            if contains_mono_face(&combined) {
                self.mono = true;
                self.style_tail.clear();
                return;
            }
        }
        if contains_mono_face(text) {
            self.mono = true;
            self.style_tail.clear();
            return;
        }
        keep_tail(&mut self.style_tail, text, STYLE_TAIL_BYTES);
    }

    pub(crate) fn clear_style_tail(&mut self) {
        self.style_tail.clear();
    }

    pub(crate) fn scan_serif_chunk(&mut self, chunk: &str) {
        if self.serif || chunk.is_empty() {
            return;
        }
        let min_match = if self.serif_scanned_prefix {
            SERIF_LOOKBEHIND
        } else {
            0
        };
        if !self.serif_tail.is_empty() {
            let take = floor_prefix(chunk, SERIF_TAIL_BYTES);
            let mut combined = String::with_capacity(self.serif_tail.len() + take.len());
            combined.push_str(&self.serif_tail);
            combined.push_str(take);
            if combined.len() > SERIF_TAIL_BYTES {
                let scan_end = floor_char_boundary(&combined, combined.len() - SERIF_LOOKAHEAD);
                if contains_serif_hint_range(&combined, min_match, scan_end) {
                    self.serif = true;
                    self.serif_tail.clear();
                    return;
                }
                self.serif_scanned_prefix = true;
            }
        }
        if chunk.len() > SERIF_TAIL_BYTES {
            let scan_start = if self.serif_scanned_prefix {
                SERIF_LOOKBEHIND
            } else {
                0
            };
            let scan_end = floor_char_boundary(chunk, chunk.len() - SERIF_LOOKAHEAD);
            if contains_serif_hint_range(chunk, scan_start, scan_end) {
                self.serif = true;
                self.serif_tail.clear();
                return;
            }
            self.serif_scanned_prefix = true;
        }
        keep_tail(&mut self.serif_tail, chunk, SERIF_TAIL_BYTES);
    }

    pub(crate) fn finish_serif(&mut self) {
        if !self.serif && !self.serif_tail.is_empty() {
            let min_match = if self.serif_scanned_prefix {
                SERIF_LOOKBEHIND
            } else {
                0
            };
            if contains_serif_hint_range(&self.serif_tail, min_match, self.serif_tail.len()) {
                self.serif = true;
            }
            self.serif_tail.clear();
        }
    }

    pub(crate) fn check_lang_attr(&mut self, value: &str) {
        if self.cjk_jp && self.cjk_tc {
            return;
        }
        let b = value.trim_start().as_bytes();
        if !self.cjk_jp && b.len() >= 2 && b[..2].eq_ignore_ascii_case(b"ja") {
            let boundary = b.get(2).is_none_or(|c| !c.is_ascii_alphanumeric());
            if boundary {
                self.cjk_jp = true;
            }
        }
        if !self.cjk_tc
            && b.len() >= 5
            && b[..2].eq_ignore_ascii_case(b"zh")
            && matches!(b[2], b'-' | b'_')
        {
            let rest = &b[3..];
            let matched_len = if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(b"hant") {
                Some(4)
            } else if rest.len() >= 2
                && (rest[..2].eq_ignore_ascii_case(b"tw")
                    || rest[..2].eq_ignore_ascii_case(b"hk")
                    || rest[..2].eq_ignore_ascii_case(b"mo"))
            {
                Some(2)
            } else {
                None
            };
            if let Some(n) = matched_len {
                let boundary = rest.get(n).is_none_or(|c| !c.is_ascii_alphanumeric());
                if boundary {
                    self.cjk_tc = true;
                }
            }
        }
    }
}

fn floor_char_boundary(s: &str, mut end: usize) -> usize {
    if end >= s.len() {
        return s.len();
    }
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn floor_prefix(s: &str, max_bytes: usize) -> &str {
    &s[..floor_char_boundary(s, max_bytes)]
}

fn keep_tail(buf: &mut String, text: &str, max_bytes: usize) {
    if text.len() >= max_bytes {
        let mut start = text.len() - max_bytes;
        while start < text.len() && !text.is_char_boundary(start) {
            start += 1;
        }
        buf.clear();
        buf.push_str(&text[start..]);
        return;
    }
    buf.push_str(text);
    if buf.len() > max_bytes {
        let mut start = buf.len() - max_bytes;
        while start < buf.len() && !buf.is_char_boundary(start) {
            start += 1;
        }
        buf.drain(..start);
    }
}

#[inline]
pub(crate) fn is_event_handler_attr(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() >= 3
        && b[0].eq_ignore_ascii_case(&b'o')
        && b[1].eq_ignore_ascii_case(&b'n')
        && b[2..].iter().all(|&c| is_ascii_word(c))
}

#[inline]
fn is_ascii_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Matches `/(?:monospace|font-mono|DM(?:%20|\+|\s)+Mono)/i`.
pub(crate) fn contains_mono_face(text: &str) -> bool {
    let bytes = text.as_bytes();
    let len = bytes.len();
    if len < 7 {
        return false;
    }
    let mut i = 0;
    while i < len {
        match bytes[i] {
            b'm' | b'M' => {
                if i + 9 <= len && bytes[i..i + 9].eq_ignore_ascii_case(b"monospace") {
                    return true;
                }
            }
            b'f' | b'F' => {
                if i + 9 <= len && bytes[i..i + 9].eq_ignore_ascii_case(b"font-mono") {
                    return true;
                }
            }
            b'd' | b'D' => {
                if i + 7 <= len
                    && bytes[i + 1].eq_ignore_ascii_case(&b'm')
                    && match_dm_mono(&bytes[i + 2..])
                {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn match_dm_mono(rest: &[u8]) -> bool {
    let mut j = 0;
    let mut saw_sep = false;
    while j < rest.len() {
        let b = rest[j];
        if b == b'+' || b.is_ascii_whitespace() {
            saw_sep = true;
            j += 1;
        } else if b == b'%' && j + 2 < rest.len() && rest[j + 1] == b'2' && rest[j + 2] == b'0' {
            saw_sep = true;
            j += 3;
        } else {
            break;
        }
    }
    saw_sep && j + 4 <= rest.len() && rest[j..j + 4].eq_ignore_ascii_case(b"mono")
}

/// Scans match starts in `text[min_match..limit]` while tracking lookbehind from 0 and lookahead to end.
fn contains_serif_hint_range(text: &str, min_match: usize, limit: usize) -> bool {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let limit = limit.min(len);
    if len < 5 || limit <= min_match {
        return false;
    }
    let mut i = 0;
    let mut sans_serif_end = usize::MAX;
    while i < limit {
        let b = bytes[i].to_ascii_lowercase();
        let word_before = i == 0 || !is_ascii_word(bytes[i - 1]);
        match b {
            b's' => {
                if i + 10 <= len && bytes[i..i + 10].eq_ignore_ascii_case(b"sans-serif") {
                    sans_serif_end = i + 10;
                    i += 10;
                    continue;
                }
                if i + 5 <= len && bytes[i..i + 5].eq_ignore_ascii_case(b"serif") {
                    let end = i + 5;
                    let boundary_before = word_before || i == sans_serif_end;
                    let boundary_after = end == len
                        || !is_ascii_word(bytes[end])
                        || (end + 10 <= len
                            && bytes[end..end + 10].eq_ignore_ascii_case(b"sans-serif"));
                    if i >= min_match && boundary_before && boundary_after {
                        return true;
                    }
                    i += 5;
                    continue;
                }
                if i >= min_match
                    && word_before
                    && (match_word(bytes, i, b"slabo")
                        || match_word(bytes, i, b"sabon")
                        || match_two_words(bytes, i, b"source", b"serif"))
                {
                    return true;
                }
            }
            b't' if i >= min_match && word_before => {
                if match_word(bytes, i, b"times") {
                    return true;
                }
            }
            b'g' if i >= min_match && word_before => {
                if match_word(bytes, i, b"georgia") || match_word(bytes, i, b"garamond") {
                    return true;
                }
            }
            b'c' if i >= min_match && word_before => {
                if match_word(bytes, i, b"cambria") || match_word(bytes, i, b"constantia") {
                    return true;
                }
            }
            b'p' if i >= min_match && word_before => {
                if match_word(bytes, i, b"palatino")
                    || match_word(bytes, i, b"playfair")
                    || match_two_words(bytes, i, b"pt", b"serif")
                {
                    return true;
                }
            }
            b'b' if i >= min_match && word_before => {
                if match_word(bytes, i, b"baskerville")
                    || match_two_words(bytes, i, b"book", b"antiqua")
                {
                    return true;
                }
            }
            b'd' if i >= min_match && word_before => {
                if match_word(bytes, i, b"didot") || match_two_words(bytes, i, b"dm", b"serif") {
                    return true;
                }
            }
            b'm' if i >= min_match && word_before => {
                if match_word(bytes, i, b"merriweather") {
                    return true;
                }
            }
            b'n' if i >= min_match && word_before => {
                if match_two_words(bytes, i, b"noto", b"serif") {
                    return true;
                }
            }
            b'r' if i >= min_match && word_before => {
                if match_two_words(bytes, i, b"roboto", b"slab") {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

#[inline]
fn match_word(bytes: &[u8], i: usize, word: &[u8]) -> bool {
    let end = i + word.len();
    end <= bytes.len()
        && bytes[i..end].eq_ignore_ascii_case(word)
        && (end == bytes.len() || !is_ascii_word(bytes[end]))
}

#[inline]
fn match_two_words(bytes: &[u8], i: usize, first: &[u8], second: &[u8]) -> bool {
    let mid = i + first.len();
    if mid >= bytes.len() || !bytes[i..mid].eq_ignore_ascii_case(first) {
        return false;
    }
    let mut j = mid;
    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    j > mid && match_word(bytes, j, second)
}

#[inline]
pub(crate) fn is_emoji_bmp(cp: u32) -> bool {
    matches!(
        cp,
        0x231A..=0x231B
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0xFE0F
    )
}

#[inline]
pub(crate) fn is_cjk(cp: u32) -> bool {
    matches!(
        cp,
        0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

#[inline]
pub(crate) fn is_kana(cp: u32) -> bool {
    matches!(cp, 0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F)
}

#[inline]
pub(crate) fn is_symbols2_exclusive(cp: u32) -> bool {
    matches!(
        cp,
        0x21AF
            | 0x21E6..=0x21F0
            | 0x21F3
            | 0x2218..=0x2219
            | 0x2299
            | 0x22C4..=0x22C6
            | 0x2316
            | 0x2318
            | 0x231A..=0x231B
            | 0x2324..=0x2328
            | 0x232B
            | 0x237B
            | 0x237D..=0x237F
            | 0x23CE..=0x23CF
            | 0x23E9..=0x23EA
            | 0x23ED..=0x23EF
            | 0x23F1..=0x2426
            | 0x2440..=0x244A
            | 0x25A0..=0x25CB
            | 0x25CD..=0x2609
            | 0x260E..=0x2612
            | 0x2614..=0x2623
            | 0x2630..=0x2637
            | 0x263C
            | 0x2654..=0x2668
            | 0x267F..=0x268F
            | 0x269E..=0x26A1
            | 0x26AA..=0x26AC
            | 0x26BD..=0x26CD
            | 0x26CF..=0x26E1
            | 0x2700..=0x2704
            | 0x2706..=0x2709
            | 0x270B..=0x271C
            | 0x2722..=0x2727
            | 0x2729..=0x274B
            | 0x274D
            | 0x274F..=0x2753
            | 0x2756..=0x2775
            | 0x2794
            | 0x2798..=0x27AF
            | 0x27B1..=0x27BE
            | 0x2800..=0x28FF
            | 0x2981
            | 0x29BF
            | 0x29EB
            | 0x2B00..=0x2B0D
            | 0x2B12..=0x2B2F
            | 0x2B4D..=0x2B73
            | 0x2B76..=0x2B95
            | 0x2B97..=0x2BFD
            | 0x2BFF
    )
}

#[inline]
pub(crate) fn is_math_exclusive(cp: u32) -> bool {
    matches!(
        cp,
        0x219A..=0x21AE
            | 0x21B0..=0x21E5
            | 0x21F1..=0x21F2
            | 0x21F4..=0x2211
            | 0x2213..=0x2217
            | 0x221A..=0x2298
            | 0x229A..=0x22C3
            | 0x22C7..=0x22FF
            | 0x2310
            | 0x2319
            | 0x2320..=0x2321
            | 0x2336..=0x237A
            | 0x2395
            | 0x239B..=0x23AE
            | 0x23B0..=0x23B9
            | 0x23DC..=0x23E1
            | 0x2500
            | 0x2506
            | 0x250C
            | 0x2510
            | 0x2514
            | 0x2518
            | 0x2550
            | 0x2571..=0x2572
            | 0x2577
            | 0x2580
            | 0x2584
            | 0x2588
            | 0x258C
            | 0x2590..=0x2593
            | 0x27C0..=0x27FF
            | 0x2900..=0x2920
            | 0x2923..=0x2980
            | 0x2982..=0x29BE
            | 0x29C0..=0x29EA
            | 0x29EC..=0x2AFF
            | 0x2B0E..=0x2B11
            | 0x2B30..=0x2B4C
            | 0x2BFE
    )
}

#[inline]
pub(crate) fn script_mask(cp: u32) -> u32 {
    if cp == 0x10FB {
        return (1 << 0) | (1 << 17); // Latn + Geor
    }
    let bit = match cp {
        0x1ABF..=0x1AC0
        | 0x1AC5
        | 0x1AC7..=0x1ACE
        | 0x1DF6..=0x1DF9
        | 0x2E43..=0x2E5D
        | 0xA700..=0xA716
        | 0xA7AF
        | 0xA7B8..=0xA7CA
        | 0xA7D0..=0xA7D1
        | 0xA7D3
        | 0xA7D5..=0xA7D9
        | 0xA7F2..=0xA7F6
        | 0xAB66..=0xAB6B
        | 0xFB00
        | 0xFB05..=0xFB06 => 0, // Latn
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            1 // Arab
        }
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => 2, // Hebr
        0x0900..=0x097F | 0xA8E0..=0xA8FF => 3, // Deva
        0x0E00..=0x0E7F => 4,                   // Thai
        0x0980..=0x09FF => 5,                   // Beng
        0x0B80..=0x0BFF => 6,                   // Taml
        0x1200..=0x137F | 0x1380..=0x139F | 0x2D80..=0x2DDF => 7, // Ethi
        0x0A00..=0x0A7F => 8,                   // Guru
        0x0A80..=0x0AFF => 9,                   // Gujr
        0x0C80..=0x0CFF => 10,                  // Knda
        0x0D00..=0x0D7F => 11,                  // Mlym
        0x0C00..=0x0C7F => 12,                  // Telu
        0x0D80..=0x0DFF => 13,                  // Sinh
        0x1000..=0x109F | 0xAA60..=0xAA7F | 0xA9E0..=0xA9FF => 14, // Mymr
        0x1780..=0x17FF | 0x19E0..=0x19FF => 15, // Khmr
        0x0E80..=0x0EFF => 16,                  // Laoo
        0x10A0..=0x10FF | 0x2D00..=0x2D2F | 0x1C90..=0x1CBF => 17, // Geor
        0x0530..=0x058F | 0xFB13..=0xFB17 => 18, // Armn
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF | 0xFFA0..=0xFFDC => {
            19
        } // Hang
        _ => return 0,
    };
    1u32 << bit
}
