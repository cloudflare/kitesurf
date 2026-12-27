// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::ops::Range;

use crate::parser::RegExpFlags;

/// Single-class ASCII RegExp forms scanned directly without the backtracking VM.
/// Only matched on verified ASCII inputs (`TextView::Ascii`) without `y` or `d`.
#[derive(Clone, Copy, Debug)]
pub(super) enum FastAsciiClass {
    WordRun,
    WordRunBounded,
    SpaceRun,
    DigitRun,
    NonWordRun,
    WordChar,
    SpaceChar,
    DigitChar,
    NonWordChar,
    LeadingSpace,
    TrailingSpace,
    TrimSpace,
    LeadingByte(u8),
    EdgeByte(u8),
    AsciiClass {
        mask: [u64; 2],
        negated: bool,
        plus: bool,
    },
    Thousands,
    NonAsciiOnly,
}

#[inline(always)]
pub(super) fn is_word(b: u8) -> bool {
    (b | 32).wrapping_sub(b'a') < 26 || b.wrapping_sub(b'0') < 10 || b == b'_'
}

#[inline(always)]
fn is_non_word(b: u8) -> bool {
    !is_word(b)
}

#[inline(always)]
fn is_space(b: u8) -> bool {
    b == b' ' || b.wrapping_sub(9) < 5
}

#[inline(always)]
pub(super) fn is_digit(b: u8) -> bool {
    b.wrapping_sub(b'0') < 10
}

fn hex_val(u: u16) -> Option<u16> {
    match u {
        0x30..=0x39 => Some(u - 0x30),
        0x41..=0x46 => Some(u - 0x41 + 10),
        0x61..=0x66 => Some(u - 0x61 + 10),
        _ => None,
    }
}

#[optimize(size)]
fn is_non_ascii_single(units: &[u16]) -> bool {
    let valid = |v: u16| v >= 0x80 && !(0xD800..=0xDFFF).contains(&v);
    match units {
        [u] => valid(*u),
        [slash, kind, a, b, c, d] if *slash == 0x5C && *kind == 0x75 => {
            let mut value = 0u16;
            for digit in [*a, *b, *c, *d] {
                let Some(nibble) = hex_val(digit) else {
                    return false;
                };
                value = (value << 4) | nibble;
            }
            valid(value)
        }
        [slash, kind, a, b] if *slash == 0x5C && *kind == 0x78 => {
            let (Some(hi), Some(lo)) = (hex_val(*a), hex_val(*b)) else {
                return false;
            };
            ((hi << 4) | lo) >= 0x80
        }
        _ => false,
    }
}

fn is_plain_ascii(b: u8) -> bool {
    b < 0x80 && !b"^$\\.*+?()[]{}|".contains(&b)
}

#[optimize(size)]
fn decode_class_escape(b: u8) -> Option<u8> {
    match b {
        b't' => Some(b'\t'),
        b'n' => Some(b'\n'),
        b'r' => Some(b'\r'),
        b'f' => Some(0x0C),
        b'v' => Some(0x0B),
        b'^' | b'$' | b'\\' | b'.' | b'*' | b'+' | b'?' | b'(' | b')' | b'[' | b']' | b'{'
        | b'}' | b'|' | b'/' | b'-' => Some(b),
        _ => None,
    }
}

fn parse_single_ascii_atom(slice: &[u8]) -> Option<u8> {
    match slice {
        [b] if is_plain_ascii(*b) => Some(*b),
        [b'\\', e] => decode_class_escape(*e),
        _ => None,
    }
}

#[optimize(size)]
fn parse_edge_or_leading_byte(pat: &[u8]) -> Option<FastAsciiClass> {
    if pat.first() != Some(&b'^') {
        return None;
    }
    if let Some(c) = parse_single_ascii_atom(&pat[1..]) {
        return Some(FastAsciiClass::LeadingByte(c));
    }
    if pat.last() != Some(&b'$') || pat.len() < 3 {
        return None;
    }
    let mid = &pat[1..pat.len() - 1];
    let mut sides = mid.split(|&b| b == b'|');
    let left = parse_single_ascii_atom(sides.next()?)?;
    let right = parse_single_ascii_atom(sides.next()?)?;
    (left == right && sides.next().is_none()).then_some(FastAsciiClass::EdgeByte(left))
}

fn parse_class_item(inner: &[u8], at: usize) -> Option<(u8, usize)> {
    let b = *inner.get(at)?;
    if b == b'\\' {
        let escaped = decode_class_escape(*inner.get(at + 1)?)?;
        return Some((escaped, at + 2));
    }
    (b != b']').then_some((b, at + 1))
}

#[optimize(size)]
fn parse_ascii_class(pat: &[u8]) -> Option<FastAsciiClass> {
    let (body, plus) = match pat.split_last() {
        Some((&b'+', head)) if head.first() == Some(&b'[') => (head, true),
        _ => (pat, false),
    };
    let inner = body.strip_prefix(b"[")?.strip_suffix(b"]")?;
    if inner.is_empty() {
        return None;
    }
    let (negated, inner) = match inner.split_first() {
        Some((&b'^', rest)) => (true, rest),
        _ => (false, inner),
    };
    if inner.is_empty() {
        return None;
    }
    let mut mask = [0u64; 2];
    let mut at = 0usize;
    while at < inner.len() {
        let (first, next) = parse_class_item(inner, at)?;
        if inner.get(next) == Some(&b'-') && next + 1 < inner.len() {
            let (last, after) = parse_class_item(inner, next + 1)?;
            if first > last {
                return None;
            }
            for c in first..=last {
                mask[(c >> 6) as usize] |= 1u64 << (c & 63);
            }
            at = after;
        } else {
            mask[(first >> 6) as usize] |= 1u64 << (first & 63);
            at = next;
        }
    }
    Some(FastAsciiClass::AsciiClass {
        mask,
        negated,
        plus,
    })
}

#[inline(always)]
fn class_matches(mask: [u64; 2], negated: bool, b: u8) -> bool {
    if b >= 128 {
        return negated;
    }
    (((mask[(b >> 6) as usize] >> (b & 63)) & 1) != 0) != negated
}

#[inline(always)]
fn find_all_runs(bytes: &[u8], pred: impl Fn(u8) -> bool) -> Vec<Range<u32>> {
    let mut ranges = Vec::new();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        if !pred(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < len && pred(bytes[i]) {
            i += 1;
        }
        if ranges.is_empty() && len >= 256 {
            ranges.reserve((len / 16).clamp(8, 4096));
        }
        ranges.push(start as u32..i as u32);
    }
    ranges
}

#[inline(always)]
fn find_all_chars(bytes: &[u8], pred: impl Fn(u8) -> bool) -> Vec<Range<u32>> {
    let mut ranges = Vec::new();
    let len = bytes.len();
    for (i, &b) in bytes.iter().enumerate() {
        if !pred(b) {
            continue;
        }
        if ranges.is_empty() && len >= 256 {
            ranges.reserve((len / 16).clamp(8, 4096));
        }
        ranges.push(i as u32..(i + 1) as u32);
    }
    ranges
}

#[inline(always)]
fn find_first_run(bytes: &[u8], mut i: usize, pred: impl Fn(u8) -> bool) -> Option<Range<u32>> {
    let len = bytes.len();
    while i < len && !pred(bytes[i]) {
        i += 1;
    }
    if i >= len {
        return None;
    }
    let start = i;
    i += 1;
    while i < len && pred(bytes[i]) {
        i += 1;
    }
    Some(start as u32..i as u32)
}

#[inline(always)]
fn find_first_char(bytes: &[u8], from: usize, pred: impl Fn(u8) -> bool) -> Option<Range<u32>> {
    let slice = bytes.get(from..)?;
    let rel = slice.iter().position(|&b| pred(b))?;
    let start = (from + rel) as u32;
    Some(start..start + 1)
}

#[inline(always)]
fn leading_space(bytes: &[u8]) -> Option<Range<u32>> {
    let mut i = 0usize;
    while i < bytes.len() && is_space(bytes[i]) {
        i += 1;
    }
    (i > 0).then_some(0..i as u32)
}

#[inline(always)]
fn trailing_space(bytes: &[u8], from: usize) -> Option<Range<u32>> {
    let len = bytes.len();
    if from >= len || !is_space(bytes[len - 1]) {
        return None;
    }
    let mut i = len - 1;
    while i > from && is_space(bytes[i - 1]) {
        i -= 1;
    }
    Some(i as u32..len as u32)
}

impl FastAsciiClass {
    #[inline(always)]
    pub(super) fn supports_capture_free(self) -> bool {
        !matches!(self, Self::Thousands)
    }

    #[inline(always)]
    pub(super) fn supports_latin1(self) -> bool {
        matches!(
            self,
            Self::LeadingByte(_) | Self::EdgeByte(_) | Self::AsciiClass { .. }
        )
    }

    #[optimize(size)]
    pub(super) fn from_pattern(units: &[u16], flags: RegExpFlags) -> Option<Self> {
        if flags.0 & (RegExpFlags::STICKY | RegExpFlags::HAS_INDICES) != 0 {
            return None;
        }
        if flags.0 & RegExpFlags::IGNORE_CASE == 0 && is_non_ascii_single(units) {
            return Some(Self::NonAsciiOnly);
        }
        if units.is_empty() || units.len() > 32 {
            return None;
        }
        let mut buf = [0u8; 32];
        for (dst, &unit) in buf.iter_mut().zip(units) {
            if unit >= 128 {
                return None;
            }
            *dst = unit as u8;
        }
        let pat = &buf[..units.len()];
        let multiline = flags.0 & RegExpFlags::MULTILINE != 0;
        let exact = match pat {
            b"\\w+" => Some(Self::WordRun),
            b"\\b\\w+\\b" => Some(Self::WordRunBounded),
            b"\\s+" => Some(Self::SpaceRun),
            b"\\d+" => Some(Self::DigitRun),
            b"\\W+" => Some(Self::NonWordRun),
            b"\\w" => Some(Self::WordChar),
            b"\\s" => Some(Self::SpaceChar),
            b"\\d" => Some(Self::DigitChar),
            b"\\W" => Some(Self::NonWordChar),
            b"^\\s+" if !multiline => Some(Self::LeadingSpace),
            b"\\s+$" if !multiline => Some(Self::TrailingSpace),
            b"^\\s+|\\s+$" if !multiline => Some(Self::TrimSpace),
            b"\\B(?=(\\d{3})+(?!\\d))" => Some(Self::Thousands),
            _ => None,
        };
        if exact.is_some() {
            return exact;
        }
        if flags.0 & RegExpFlags::IGNORE_CASE != 0 {
            return None;
        }
        if !multiline && let Some(edge) = parse_edge_or_leading_byte(pat) {
            return Some(edge);
        }
        if flags.0 & (RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS) == 0
            && let Some(class) = parse_ascii_class(pat)
        {
            return Some(class);
        }
        None
    }

    pub(super) fn find_all(self, bytes: &[u8]) -> Vec<Range<u32>> {
        match self {
            Self::WordRun | Self::WordRunBounded => find_all_runs(bytes, is_word),
            Self::SpaceRun => find_all_runs(bytes, is_space),
            Self::DigitRun => find_all_runs(bytes, is_digit),
            Self::NonWordRun => find_all_runs(bytes, is_non_word),
            Self::WordChar => find_all_chars(bytes, is_word),
            Self::SpaceChar => find_all_chars(bytes, is_space),
            Self::DigitChar => find_all_chars(bytes, is_digit),
            Self::NonWordChar => find_all_chars(bytes, is_non_word),
            Self::LeadingSpace => leading_space(bytes).into_iter().collect(),
            Self::TrailingSpace => trailing_space(bytes, 0).into_iter().collect(),
            Self::TrimSpace => {
                let mut ranges = Vec::new();
                let start_after = match leading_space(bytes) {
                    Some(lead) => {
                        let end = lead.end as usize;
                        ranges.push(lead);
                        end
                    }
                    None => 0,
                };
                if let Some(trail) = trailing_space(bytes, start_after) {
                    ranges.push(trail);
                }
                ranges
            }
            Self::LeadingByte(c) => {
                let mut ranges = Vec::new();
                if bytes.first() == Some(&c) {
                    ranges.push(0..1);
                }
                ranges
            }
            Self::EdgeByte(c) => {
                let mut ranges = Vec::new();
                let len = bytes.len();
                if bytes.first() == Some(&c) {
                    ranges.push(0..1);
                }
                if len > 1 && bytes[len - 1] == c {
                    ranges.push((len - 1) as u32..len as u32);
                }
                ranges
            }
            Self::AsciiClass {
                mask,
                negated,
                plus,
            } => {
                let pred = |b| class_matches(mask, negated, b);
                if plus {
                    find_all_runs(bytes, pred)
                } else {
                    find_all_chars(bytes, pred)
                }
            }
            Self::NonAsciiOnly | Self::Thousands => Vec::new(),
        }
    }

    pub(super) fn find_first(self, bytes: &[u8], from: usize) -> Option<Range<u32>> {
        match self {
            Self::WordRun => find_first_run(bytes, from, is_word),
            Self::WordRunBounded => {
                let mut i = from;
                if i > 0 && i < bytes.len() && is_word(bytes[i - 1]) {
                    while i < bytes.len() && is_word(bytes[i]) {
                        i += 1;
                    }
                }
                find_first_run(bytes, i, is_word)
            }
            Self::SpaceRun => find_first_run(bytes, from, is_space),
            Self::DigitRun => find_first_run(bytes, from, is_digit),
            Self::NonWordRun => find_first_run(bytes, from, is_non_word),
            Self::WordChar => find_first_char(bytes, from, is_word),
            Self::SpaceChar => find_first_char(bytes, from, is_space),
            Self::DigitChar => find_first_char(bytes, from, is_digit),
            Self::NonWordChar => find_first_char(bytes, from, is_non_word),
            Self::LeadingSpace => (from == 0).then(|| leading_space(bytes)).flatten(),
            Self::TrailingSpace => trailing_space(bytes, from),
            Self::TrimSpace => {
                if from == 0 {
                    leading_space(bytes).or_else(|| trailing_space(bytes, 0))
                } else {
                    trailing_space(bytes, from)
                }
            }
            Self::LeadingByte(c) => (from == 0 && bytes.first() == Some(&c)).then_some(0..1),
            Self::EdgeByte(c) => {
                if from == 0 && bytes.first() == Some(&c) {
                    return Some(0..1);
                }
                let len = bytes.len();
                if !bytes.is_empty() && from < len && bytes[len - 1] == c {
                    Some((len - 1) as u32..len as u32)
                } else {
                    None
                }
            }
            Self::AsciiClass {
                mask,
                negated,
                plus,
            } => {
                let pred = |b| class_matches(mask, negated, b);
                if plus {
                    find_first_run(bytes, from, pred)
                } else {
                    find_first_char(bytes, from, pred)
                }
            }
            Self::NonAsciiOnly | Self::Thousands => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fast_ascii_class_matches_v8_on_boundaries_and_trim() {
        let cases = [
            (r#""   ".replace(/^\s+|\s+$/g, "X")"#, "X"),
            (r#""".replace(/^\s+|\s+$/g, "X")"#, ""),
            (r#""  hi  ".replace(/^\s+|\s+$/g, "X")"#, "XhiX"),
            (r#""hi  ".replace(/^\s+|\s+$/g, "X")"#, "hiX"),
            (r#""  hi".replace(/^\s+|\s+$/g, "X")"#, "Xhi"),
            (r#""hi".replace(/^\s+|\s+$/g, "X")"#, "hi"),
            (r#""  a\n  b  ".replace(/^\s+|\s+$/g, "X")"#, "Xa\n  bX"),
            (r#""  a\n  b  ".replace(/^\s+|\s+$/gm, "X")"#, "Xa\nXbX"),
            (r#""\t\v\f\r a \t\v\f\r".replace(/^\s+|\s+$/g, "")"#, "a"),
            (r#""  hi  ".replace(/^\s+/, "X")"#, "Xhi  "),
            (r#""  hi  ".replace(/\s+$/, "X")"#, "  hiX"),
            (
                r#"(() => {
                    const r = /\b\w+\b/g;
                    r.lastIndex = 1;
                    const a = r.test("abc def");
                    return a + ":" + r.lastIndex + ":" + RegExp.lastMatch;
                })()"#,
                "true:7:def",
            ),
            (
                r#"(() => {
                    const r = /^\s+|\s+$/g;
                    r.lastIndex = 4;
                    const a = r.test("abc   ");
                    return a + ":" + r.lastIndex + ":" + RegExp.lastMatch.length;
                })()"#,
                "true:6:2",
            ),
            (
                r#"(() => {
                    const r = /^\s+/g;
                    r.lastIndex = 1;
                    return r.test("  a") + ":" + r.lastIndex;
                })()"#,
                "false:0",
            ),
            (
                r#"(() => {
                    const r = /\s+$/g;
                    r.lastIndex = 3;
                    return r.test("a  ") + ":" + r.lastIndex;
                })()"#,
                "false:0",
            ),
            (
                r#""a_1 2b café".replace(/\b\w+\b/g, m => "[" + m + "]")"#,
                "[a_1] [2b] [caf]é",
            ),
            (
                r#"(() => {
                    const r = /\w+/y;
                    r.lastIndex = 1;
                    return r.test(" a") + ":" + r.lastIndex;
                })()"#,
                "true:2",
            ),
            (
                r#"(() => {
                    const r = /\s+/d;
                    const m = r.exec("a  b");
                    return m.indices[0].join(",");
                })()"#,
                "1,3",
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(
                crate::eval_fresh(source).expect("fast ascii class"),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn fast_ascii_class_respects_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(r#"var big = "a".repeat(80000);"#)
            .expect("setup");
        for source in [
            r#"big.replace(/\w+/g, "x")"#,
            r#"big.replace(/^\s+|\s+$/g, "x")"#,
        ] {
            engine.realm_mut().vm.reset_fuel(1_000);
            let error = engine.eval_script(source).expect_err("fuel");
            assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        }
        engine.realm_mut().vm.reset_fuel(u64::MAX);
    }
}
