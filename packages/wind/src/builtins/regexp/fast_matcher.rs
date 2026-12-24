// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast zero-backtracking ASCII RegExp matcher bypassing `regress` for common patterns.

use std::ops::Range;

use smallvec::SmallVec;

use crate::parser::RegExpFlags;

mod parse;
mod simd;

/// 128-bit ASCII byte membership set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct AsciiSet([u64; 2]);

impl AsciiSet {
    #[inline(always)]
    fn insert(&mut self, b: u8) {
        if b < 128 {
            self.0[(b >> 6) as usize] |= 1u64 << (b & 63);
        }
    }

    fn insert_icase(&mut self, b: u8, icase: bool) {
        self.insert(b);
        if icase && b.is_ascii_alphabetic() {
            self.insert(b ^ 0x20);
        }
    }

    fn insert_range(&mut self, lo: u8, hi: u8, icase: bool) {
        for b in lo..=hi.min(127) {
            self.insert_icase(b, icase);
        }
    }

    fn union(&mut self, other: Self) {
        self.0[0] |= other.0[0];
        self.0[1] |= other.0[1];
    }

    fn invert_ascii(&mut self) {
        self.0[0] = !self.0[0];
        self.0[1] = !self.0[1];
    }

    fn is_empty(&self) -> bool {
        (self.0[0] | self.0[1]) == 0
    }

    fn is_disjoint(&self, other: &Self) -> bool {
        (self.0[0] & other.0[0]) == 0 && (self.0[1] & other.0[1]) == 0
    }

    #[inline(always)]
    fn contains(&self, b: u8) -> bool {
        b < 128 && (self.0[(b >> 6) as usize] & (1u64 << (b & 63))) != 0
    }

    fn count(&self) -> u32 {
        self.0[0].count_ones() + self.0[1].count_ones()
    }

    fn single_byte(&self) -> Option<u8> {
        if self.count() != 1 {
            return None;
        }
        if self.0[0] != 0 {
            Some(self.0[0].trailing_zeros() as u8)
        } else {
            Some(64 + self.0[1].trailing_zeros() as u8)
        }
    }

    fn pair_bytes(&self) -> Option<(u8, u8)> {
        if self.count() != 2 {
            return None;
        }
        let mut out = [0u8; 2];
        let mut n = 0usize;
        for (w, &word) in self.0.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                out[n] = (w as u8) * 64 + bits.trailing_zeros() as u8;
                n += 1;
                bits &= bits - 1;
            }
        }
        Some((out[0], out[1]))
    }

    fn digits() -> Self {
        let mut s = Self::default();
        s.insert_range(b'0', b'9', false);
        s
    }

    fn word() -> Self {
        let mut s = Self::digits();
        s.insert_range(b'A', b'Z', false);
        s.insert_range(b'a', b'z', false);
        s.insert(b'_');
        s
    }

    fn space() -> Self {
        let mut s = Self::default();
        for b in [b' ', b'\t', b'\n', b'\r', 0x0B, 0x0C] {
            s.insert(b);
        }
        s
    }

    fn dot(dot_all: bool) -> Self {
        let mut s = Self([u64::MAX, u64::MAX]);
        if !dot_all {
            s.0[0] &= !((1u64 << b'\n') | (1u64 << b'\r'));
        }
        s
    }

    #[inline]
    fn find_first(&self, bytes: &[u8], from: usize) -> Option<usize> {
        let tail = bytes.get(from..)?;
        if let Some(b) = self.single_byte() {
            return memchr::memchr(b, tail).map(|i| from + i);
        }
        if let Some((a, b)) = self.pair_bytes() {
            return memchr::memchr2(a, b, tail).map(|i| from + i);
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if tail.len() >= 32 {
            return simd::simd_find_first(self, bytes, from);
        }
        for (i, &b) in tail.iter().enumerate() {
            if self.contains(b) {
                return Some(from + i);
            }
        }
        None
    }

    #[inline]
    fn find_first_not(&self, bytes: &[u8], from: usize, max_end: usize) -> usize {
        let end = max_end.min(bytes.len());
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if end.saturating_sub(from) >= 32 {
            return simd::simd_find_first_not(self, bytes, from, end);
        }
        let mut i = from;
        while i < end && self.contains(bytes[i]) {
            i += 1;
        }
        i
    }
}

#[derive(Debug)]
enum SeqStep {
    Literal {
        bytes: SmallVec<[u8; 8]>,
        icase: bool,
    },
    ClassRun {
        set: AsciiSet,
        min: u32,
        max: u32,
    },
    Group {
        steps: Box<[SeqStep]>,
        first_set: AsciiSet,
        min_len: usize,
        min: u32,
        max: u32,
    },
}

impl SeqStep {
    fn first_set(&self) -> AsciiSet {
        match self {
            Self::Literal { bytes, icase } => {
                let mut s = AsciiSet::default();
                if let Some(&b) = bytes.first() {
                    s.insert_icase(b, *icase);
                }
                s
            }
            Self::ClassRun { set, .. } | Self::Group { first_set: set, .. } => *set,
        }
    }

    fn min_len(&self) -> usize {
        match self {
            Self::Literal { bytes, .. } => bytes.len(),
            Self::ClassRun { min, .. } => *min as usize,
            Self::Group { min_len, min, .. } => min_len.saturating_mul(*min as usize),
        }
    }

    #[inline]
    fn match_at(&self, bytes: &[u8], pos: usize) -> Option<usize> {
        match self {
            Self::Literal { bytes: lit, icase } => {
                let end = pos.checked_add(lit.len())?;
                let slice = bytes.get(pos..end)?;
                if !*icase {
                    return (slice == lit.as_slice()).then_some(end);
                }
                slice
                    .iter()
                    .zip(lit.iter())
                    .all(|(&a, &b)| a.eq_ignore_ascii_case(&b))
                    .then_some(end)
            }
            Self::ClassRun { set, min, max } => {
                let cap = pos.saturating_add(*max as usize);
                let end = set.find_first_not(bytes, pos, cap);
                (end - pos >= *min as usize).then_some(end)
            }
            Self::Group {
                steps, min, max, ..
            } => {
                let mut cur = pos;
                let mut count = 0u32;
                while count < *max {
                    let Some(next) = match_seq_at(bytes, cur, steps, false, false).0 else {
                        break;
                    };
                    if next <= cur {
                        break;
                    }
                    cur = next;
                    count += 1;
                }
                (count >= *min).then_some(cur)
            }
        }
    }
}

#[derive(Debug)]
enum Kind {
    SingleChar {
        set: AsciiSet,
        sticky: bool,
    },
    CharClassRun {
        set: AsciiSet,
        min: u32,
        max: u32,
        anchor_start: bool,
        anchor_end: bool,
        sticky: bool,
        multiline: bool,
    },
    DisjointSeq {
        steps: Box<[SeqStep]>,
        first_set: AsciiSet,
        min_len: usize,
        anchor_start: bool,
        anchor_end: bool,
        sticky: bool,
        multiline: bool,
    },
    LiteralAlt {
        alts: Box<[Box<[u8]>]>,
        first_set: AsciiSet,
        word_start: bool,
        word_end: bool,
        icase: bool,
        sticky: bool,
    },
}

/// Fast zero-backtracking ASCII RegExp matcher for capture-free patterns.
#[derive(Debug)]
pub(super) struct FastAsciiMatcher {
    kind: Kind,
}

#[inline(always)]
fn is_line_term(b: u8) -> bool {
    b == b'\n' || b == b'\r'
}

#[inline(always)]
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline(always)]
fn at_start_anchor(bytes: &[u8], pos: usize, multiline: bool) -> bool {
    pos == 0 || (multiline && is_line_term(bytes[pos - 1]))
}

#[inline(always)]
fn at_end_anchor(bytes: &[u8], pos: usize, multiline: bool) -> bool {
    pos == bytes.len() || (multiline && is_line_term(bytes[pos]))
}

#[inline(always)]
fn at_word_boundary(bytes: &[u8], pos: usize) -> bool {
    let left = pos > 0 && is_word_byte(bytes[pos - 1]);
    let right = pos < bytes.len() && is_word_byte(bytes[pos]);
    left != right
}

#[inline(always)]
fn charge_fuel(scanned: usize, limit: u64) -> (u64, bool) {
    let used = (scanned as u64) / 8;
    if limit != u64::MAX && used >= limit {
        (limit, true)
    } else {
        (used, false)
    }
}

impl FastAsciiMatcher {
    /// Defers long unanchored multi-step or alternation scans to `regress`'s multi-byte anchor.
    #[inline(always)]
    pub(super) fn prefers_fast(&self, tail_len: usize) -> bool {
        if tail_len <= 64 {
            return true;
        }
        match &self.kind {
            Kind::SingleChar { .. } | Kind::CharClassRun { .. } => true,
            Kind::DisjointSeq {
                anchor_start,
                sticky,
                multiline,
                ..
            } => *sticky || (*anchor_start && !*multiline),
            Kind::LiteralAlt { sticky, .. } => *sticky,
        }
    }

    /// Compiles a capture-free ASCII pattern into a fast matcher when zero-backtracking holds.
    pub(super) fn compile(units: &[u16], flags: RegExpFlags) -> Option<Self> {
        let disallowed =
            RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS | RegExpFlags::HAS_INDICES;
        if flags.0 & disallowed != 0 || units.is_empty() || units.len() > 512 {
            return None;
        }
        let mut pat = SmallVec::<[u8; 64]>::with_capacity(units.len());
        for &u in units {
            if u >= 128 {
                return None;
            }
            pat.push(u as u8);
        }
        let icase = flags.0 & RegExpFlags::IGNORE_CASE != 0;
        let multiline = flags.0 & RegExpFlags::MULTILINE != 0;
        let dot_all = flags.0 & RegExpFlags::DOT_ALL != 0;
        let sticky = flags.0 & RegExpFlags::STICKY != 0;
        if let Some(alt) = parse::try_compile_literal_alt(&pat, icase, sticky) {
            return Some(Self { kind: alt });
        }
        parse::compile_seq(&pat, icase, multiline, dot_all, sticky).map(|kind| Self { kind })
    }

    /// Searches `bytes` from `start` with fuel budget `limit`.
    pub(super) fn find_ascii(
        &self,
        bytes: &[u8],
        start: usize,
        limit: u64,
    ) -> (Option<Range<usize>>, u64, bool) {
        if start > bytes.len() {
            return (None, 0, false);
        }
        let max_scan = if limit == u64::MAX {
            bytes.len()
        } else {
            start
                .saturating_add((limit.saturating_mul(8)) as usize)
                .min(bytes.len())
        };
        let (res, furthest) = match &self.kind {
            Kind::SingleChar { set, sticky } => {
                find_single_char(bytes, start, max_scan, *set, *sticky)
            }
            Kind::CharClassRun {
                set,
                min,
                max,
                anchor_start,
                anchor_end,
                sticky,
                multiline,
            } => find_class_run(
                bytes,
                start,
                max_scan,
                *set,
                *min,
                *max,
                *anchor_start,
                *anchor_end,
                *sticky,
                *multiline,
            ),
            Kind::DisjointSeq {
                steps,
                first_set,
                min_len,
                anchor_start,
                anchor_end,
                sticky,
                multiline,
            } => find_disjoint_seq(
                bytes,
                start,
                max_scan,
                steps,
                *first_set,
                *min_len,
                *anchor_start,
                *anchor_end,
                *sticky,
                *multiline,
            ),
            Kind::LiteralAlt {
                alts,
                first_set,
                word_start,
                word_end,
                icase,
                sticky,
            } => find_literal_alt(
                bytes,
                start,
                max_scan,
                alts,
                *first_set,
                *word_start,
                *word_end,
                *icase,
                *sticky,
            ),
        };
        let scanned = furthest.saturating_sub(start);
        let match_work = res.as_ref().map_or(0, |r| usize::from(r.len() >= 2));
        let (used, exhausted) =
            charge_fuel(scanned.saturating_add(match_work.saturating_mul(8)), limit);
        if exhausted {
            (None, used, true)
        } else {
            (res, used, false)
        }
    }
}

fn find_single_char(
    bytes: &[u8],
    start: usize,
    max_scan: usize,
    set: AsciiSet,
    sticky: bool,
) -> (Option<Range<usize>>, usize) {
    if sticky {
        let hit = bytes
            .get(start)
            .filter(|&&b| set.contains(b))
            .map(|_| start..start + 1);
        return (hit, start + 1);
    }
    let slice = &bytes[..max_scan];
    match set.find_first(slice, start) {
        Some(pos) => (Some(pos..pos + 1), pos + 1),
        None => (None, max_scan),
    }
}

#[allow(clippy::too_many_arguments)]
fn find_class_run(
    bytes: &[u8],
    start: usize,
    max_scan: usize,
    set: AsciiSet,
    min: u32,
    max: u32,
    anchor_start: bool,
    anchor_end: bool,
    sticky: bool,
    multiline: bool,
) -> (Option<Range<usize>>, usize) {
    let min_u = min as usize;
    let mut pos = start;
    while pos <= max_scan {
        if anchor_start && !at_start_anchor(bytes, pos, multiline) {
            if sticky || !multiline {
                return (None, start);
            }
            let Some(next) = next_line_start(bytes, pos, max_scan) else {
                return (None, max_scan);
            };
            pos = next;
            continue;
        }
        if !sticky && !anchor_start && min_u > 0 {
            let Some(next) = set.find_first(&bytes[..max_scan], pos) else {
                return (None, max_scan);
            };
            pos = next;
        }
        let end = set.find_first_not(bytes, pos, pos.saturating_add(max as usize));
        if end - pos >= min_u && (!anchor_end || at_end_anchor(bytes, end, multiline)) {
            return (Some(pos..end), end);
        }
        if sticky || (anchor_start && !multiline) {
            return (None, end);
        }
        pos = if end > pos { end } else { pos + 1 };
    }
    (None, max_scan)
}

#[allow(clippy::too_many_arguments)]
fn find_disjoint_seq(
    bytes: &[u8],
    start: usize,
    max_scan: usize,
    steps: &[SeqStep],
    first_set: AsciiSet,
    min_len: usize,
    anchor_start: bool,
    anchor_end: bool,
    sticky: bool,
    multiline: bool,
) -> (Option<Range<usize>>, usize) {
    let mut pos = start;
    while pos + min_len <= max_scan {
        if anchor_start && !at_start_anchor(bytes, pos, multiline) {
            if sticky || !multiline {
                return (None, start);
            }
            let Some(next) = next_line_start(bytes, pos, max_scan) else {
                return (None, max_scan);
            };
            pos = next;
            continue;
        }
        if !sticky && !anchor_start && !first_set.is_empty() {
            let Some(next) = first_set.find_first(&bytes[..max_scan], pos) else {
                return (None, max_scan);
            };
            pos = next;
            if pos + min_len > max_scan {
                return (None, max_scan);
            }
        }
        let (hit, reached) = match_seq_at(bytes, pos, steps, anchor_end, multiline);
        if let Some(end) = hit {
            return (Some(pos..end), end);
        }
        if sticky || (anchor_start && !multiline) {
            return (None, reached);
        }
        if let SeqStep::ClassRun {
            set, max: u32::MAX, ..
        } = steps[0]
        {
            let end0 = set.find_first_not(bytes, pos, max_scan);
            pos = end0 + 1;
        } else {
            pos += 1;
        }
    }
    (None, max_scan)
}

fn match_seq_at(
    bytes: &[u8],
    start: usize,
    steps: &[SeqStep],
    anchor_end: bool,
    multiline: bool,
) -> (Option<usize>, usize) {
    let mut cur = start;
    for step in steps {
        let Some(next) = step.match_at(bytes, cur) else {
            return (None, cur);
        };
        cur = next;
    }
    if anchor_end && !at_end_anchor(bytes, cur, multiline) {
        return (None, cur);
    }
    (Some(cur), cur)
}

#[allow(clippy::too_many_arguments)]
fn find_literal_alt(
    bytes: &[u8],
    start: usize,
    max_scan: usize,
    alts: &[Box<[u8]>],
    first_set: AsciiSet,
    word_start: bool,
    word_end: bool,
    icase: bool,
    sticky: bool,
) -> (Option<Range<usize>>, usize) {
    let mut pos = start;
    while pos < max_scan {
        if !sticky {
            let Some(next) = first_set.find_first(&bytes[..max_scan], pos) else {
                return (None, max_scan);
            };
            pos = next;
        }
        if (!word_start || at_word_boundary(bytes, pos))
            && let Some(end) = match_alt_at(bytes, pos, alts, word_end, icase)
        {
            return (Some(pos..end), end);
        }
        if sticky {
            return (None, start + 1);
        }
        pos += 1;
    }
    (None, max_scan)
}

fn match_alt_at(
    bytes: &[u8],
    pos: usize,
    alts: &[Box<[u8]>],
    word_end: bool,
    icase: bool,
) -> Option<usize> {
    for alt in alts {
        let Some(slice) = bytes.get(pos..pos + alt.len()) else {
            continue;
        };
        let eq = if icase {
            slice.eq_ignore_ascii_case(alt)
        } else {
            slice == alt.as_ref()
        };
        if eq && (!word_end || at_word_boundary(bytes, pos + alt.len())) {
            return Some(pos + alt.len());
        }
    }
    None
}

fn next_line_start(bytes: &[u8], from: usize, max_scan: usize) -> Option<usize> {
    let tail = &bytes[from..max_scan];
    let idx = memchr::memchr2(b'\n', b'\r', tail)?;
    Some(from + idx + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(pat: &str, flags: u16) -> Option<FastAsciiMatcher> {
        let units: Vec<u16> = pat.encode_utf16().collect();
        FastAsciiMatcher::compile(&units, RegExpFlags(flags))
    }

    #[test]
    fn matches_char_class_runs_and_single_char() {
        let m = compile(r"[a-zA-Z0-9_]+", 0).expect("compile");
        assert_eq!(m.find_ascii(b"  foo_12 bar", 0, u64::MAX).0, Some(2..8));
        let s = compile(r"[\r\n]", 0).expect("compile");
        assert_eq!(s.find_ascii(b"abc\ndef", 0, u64::MAX).0, Some(3..4));
    }

    #[test]
    fn matches_disjoint_seq_anchors_and_icase() {
        let m = compile(r"^[a-z0-9._%+-]+@[a-z0-9.-]+$", RegExpFlags::IGNORE_CASE).expect("c");
        assert_eq!(
            m.find_ascii(b"User@Example.COM", 0, u64::MAX).0,
            Some(0..16)
        );
        assert_eq!(m.find_ascii(b"bad email", 0, u64::MAX).0, None);
        let ml = compile(r"^foo$", RegExpFlags::MULTILINE).expect("c");
        assert_eq!(ml.find_ascii(b"bar\nfoo\nbaz", 0, u64::MAX).0, Some(4..7));
    }

    #[test]
    fn matches_literal_alt_with_word_boundaries() {
        let m = compile(r"\b(?:if|else|return)\b", 0).expect("compile");
        assert_eq!(m.find_ascii(b"iffy return x", 0, u64::MAX).0, Some(5..11));
        let sticky = compile(r"foo|bar", RegExpFlags::STICKY).expect("compile");
        assert_eq!(sticky.find_ascii(b"xfoo", 0, u64::MAX).0, None);
        assert_eq!(sticky.find_ascii(b"xfoo", 1, u64::MAX).0, Some(1..4));
    }

    #[test]
    fn bails_out_on_captures_ambiguous_and_unicode_and_charges_fuel() {
        assert!(compile(r"(foo)", 0).is_none());
        assert!(compile(r"[a-z]+[a-z]+", 0).is_none());
        assert!(compile(r"\w+", RegExpFlags::UNICODE).is_none());
        let m = compile(r"\d+", 0).expect("compile");
        let big = vec![b'a'; 1024];
        let (hit, used, exhausted) = m.find_ascii(&big, 0, 10);
        assert!(hit.is_none());
        assert!(exhausted);
        assert_eq!(used, 10);
    }

    #[test]
    fn matches_non_capturing_groups_with_disjoint_repeats() {
        let num = compile(r"^[+-]?\d+(?:\.\d+)?$", 0).expect("compile");
        assert_eq!(num.find_ascii(b"-12.5", 0, u64::MAX).0, Some(0..5));
        assert_eq!(num.find_ascii(b"+7", 0, u64::MAX).0, Some(0..2));
        assert_eq!(num.find_ascii(b"12.", 0, u64::MAX).0, None);
        let host = compile(r"^[a-z0-9]+(?:\.[a-z0-9]+)*$", RegExpFlags::IGNORE_CASE).expect("c");
        assert_eq!(host.find_ascii(b"A.b.c0", 0, u64::MAX).0, Some(0..6));
        assert_eq!(host.find_ascii(b"a..b", 0, u64::MAX).0, None);
    }

    #[test]
    fn bails_out_on_ambiguous_non_capturing_group_repeat() {
        assert!(compile(r"(?:a)+a", 0).is_none());
    }
}
