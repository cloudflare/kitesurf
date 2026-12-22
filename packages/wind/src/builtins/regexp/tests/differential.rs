// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::ops::Range;

use crate::builtins::regexp_cache::{CompiledRegExp, RegExpCache, RegExpMatch, Steps};
use crate::heap::Heap;
use crate::parser::RegExpFlags as Flags;

const ATOMS: &[&str] = &[
    "a",
    "b",
    "A",
    "k",
    "s",
    "1",
    "-",
    "\u{e9}",
    "\u{b5}",
    "\u{3c0}",
    "\u{1f600}",
    ".",
    "\\d",
    "\\D",
    "\\w",
    "\\W",
    "\\s",
    "\\S",
    "\\n",
    "\\t",
    "\\0",
    "\\x61",
    "\\u0061",
    "\\u{61}",
    "\\u{1f600}",
    "\\ud83d",
    "\\ude00",
    "\\ud83d\\ude00",
    "\\.",
    "\\/",
    "\\-",
    "\\1",
    "\\2",
    "\\k<n>",
    "\\cJ",
    "\\e",
    "{",
    "}",
    "]",
    "x{,2}",
    "[ab]",
    "[^a]",
    "[a-f]",
    "[^\\w]",
    "[\\W]",
    "[\\s\\S]",
    "[]",
    "[^]",
    "[\u{e0}-\u{fc}]",
    "[^\u{e9}]",
    "[\\d-x]",
    "[\\b]",
    "[K-k]",
    "[\u{3b1}-\u{3c9}]",
    "[\u{1f600}]",
    "[\\ud83d]",
    "[-a]",
    "[a-]",
    "[\\]]",
    "[\\x00-\\x7f]",
    "[[a]b]",
    "\\p{L}",
    "[^\\p{L}]",
];
const ASSERTIONS: &[&str] = &["^", "$", "\\b", "\\B"];
const GROUPS: &[&str] = &["(", "(", "(?:", "(?=", "(?!", "(?<=", "(?<!", "(?<n>"];
const QUANTIFIERS: &[&str] = &[
    "", "", "", "*", "+", "?", "*?", "+?", "??", "{0}", "{1}", "{2}", "{0,1}", "{1,2}", "{2,}?",
];
const FLAGS: &[u16] = &[
    0,
    Flags::IGNORE_CASE,
    Flags::MULTILINE,
    Flags::DOT_ALL,
    Flags::STICKY,
    Flags::UNICODE,
    Flags::UNICODE_SETS,
    Flags::UNICODE | Flags::IGNORE_CASE,
    Flags::UNICODE | Flags::STICKY,
    Flags::IGNORE_CASE | Flags::MULTILINE | Flags::HAS_INDICES,
];
const ASCII: &[u16] = &[
    0x61, 0x61, 0x62, 0x41, 0x4b, 0x6b, 0x73, 0x53, 0x31, 0x5f, 0x20, 0x0a, 0x2d, 0x2e, 0x2f, 0x7b,
    0,
];
const LATIN: &[u16] = &[
    0x61, 0x62, 0x41, 0x20, 0x31, 0xe9, 0xc9, 0xb5, 0xff, 0xa0, 0xdf,
];
const WIDE: &[u16] = &[
    0x61, 0x62, 0x6b, 0x20, 0xe9, 0x17f, 0x212a, 0x3c0, 0x3bc, 0x2028, 0xd83d, 0xde00, 0xd83d,
    0xde00,
];

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % sides
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.roll(items.len())]
    }

    fn term(&mut self, depth: usize, out: &mut String) {
        match self.roll(if depth == 0 { 7 } else { 10 }) {
            0 => return out.push_str(self.pick(ASSERTIONS)),
            1..=6 => out.push_str(self.pick(ATOMS)),
            _ => {
                out.push_str(self.pick(GROUPS));
                self.pattern(depth - 1, out);
                out.push(')');
                // regress never returns from some loops that repeat inside a repeated loop, as in
                // `(?:(?:a?|b)?){2}c`, so an outer group is repeated at most once.
                if depth > 1 {
                    return out.push_str(self.pick(&["", "", "?", "??"]));
                }
            }
        }
        out.push_str(self.pick(QUANTIFIERS));
    }

    fn pattern(&mut self, depth: usize, out: &mut String) {
        for _ in 0..self.roll(4) {
            self.term(depth, out);
        }
        if self.roll(4) == 0 {
            out.push('|');
            self.pattern(depth, out);
        }
    }

    fn subject(&mut self) -> Vec<u16> {
        let alphabet = self.pick(&[ASCII, LATIN, WIDE]);
        (0..self.roll(10)).map(|_| self.pick(alphabet)).collect()
    }
}

type Spans = (Range<u32>, Vec<Option<Range<u32>>>);

fn has(flags: Flags, bits: u16) -> bool {
    flags.0 & bits != 0
}

/// Matches the way it was done before subjects became views: Latin-1 text went through UTF-8, and
/// its byte offsets were translated back afterwards.
fn find(compiled: &CompiledRegExp, units: &[u16], start: usize) -> Option<regress::Match> {
    // On UTF-8 text regress fails a repeated lone surrogate even where zero repetitions would
    // match. Its UTF-16 matcher gets those patterns right, so it is the reference for them.
    let as_text = units.iter().all(|&unit| unit <= 0xff) && !compiled.needs_units();
    if !as_text && has(compiled.flags(), Flags::UNICODE | Flags::UNICODE_SETS) {
        return compiled.regex.find_from_utf16(units, start).next();
    }
    if !as_text {
        return compiled.regex.find_from_ucs2(units, start).next();
    }
    let text = String::from_utf16_lossy(units);
    let index = |byte: usize| text[..byte].chars().count();
    let from = text.char_indices().nth(start);
    let from = from.map_or(text.len(), |(byte, _)| byte);
    let mut found = compiled.regex.find_from(&text, from).next()?;
    let captures = found.captures.iter_mut().flatten();
    for range in captures.chain([&mut found.range]) {
        *range = index(range.start)..index(range.end);
    }
    Some(found)
}

/// A unicode match that is asked to start inside a surrogate pair starts at the pair, as in V8.
/// regress enters the pair, and then its debug assertions fail or it reads past the front.
fn whole_pair(units: &[u16], start: usize, flags: Flags) -> usize {
    let splits = has(flags, Flags::UNICODE | Flags::UNICODE_SETS)
        && start > 0
        && start < units.len()
        && char::decode_utf16(units[start - 1..=start].iter().copied()).count() == 1;
    start - usize::from(splits)
}

fn reference(compiled: &CompiledRegExp, units: &[u16], start: usize) -> Option<Spans> {
    let start = whole_pair(units, start, compiled.flags());
    let found = find(compiled, units, start)?;
    if compiled.is_sticky() && found.range.start != start {
        return None;
    }
    let narrow = |range: Range<usize>| range.start as u32..range.end as u32;
    let captures = found.captures.into_iter();
    Some((
        narrow(found.range),
        captures.map(|capture| capture.map(narrow)).collect(),
    ))
}

fn spans(matched: RegExpMatch) -> Spans {
    if let Some(indices) = &matched.indices {
        assert_eq!(indices[0], Some(matched.range.clone()));
        assert_eq!(indices[1..], matched.captures);
    }
    (matched.range, matched.captures)
}

fn compare(heap: &mut Heap, pattern: &str, bits: u16, subjects: &[Vec<u16>]) -> bool {
    let units: Vec<u16> = pattern.encode_utf16().collect();
    let Ok(compiled) = RegExpCache::new().compile(&units, Flags(bits)) else {
        return false;
    };
    for subject in subjects {
        let id = heap.strings.intern_utf16(subject);
        for start in 0..=subject.len() {
            let expected = reference(&compiled, subject, start);
            let actual = compiled.exec_heap(heap, id, start as u32).map(spans);
            let context = format!("/{pattern}/ {bits:#x} on {subject:x?} from {start}");
            assert_eq!(actual, expected, "{context}");
            // These subjects are too short to be worth the program for one position, so it is
            // asked directly here.
            let once = compiled.one_position.as_ref();
            let Some(once) = once.and_then(|once| once.program()) else {
                continue;
            };
            let wide = compiled.needs_units();
            let mut steps = Steps::new(u64::MAX);
            let actual = heap.strings.with_view(id, wide, |text| {
                compiled.exec_with(Some(once), text, start, &mut steps)
            });
            assert_eq!(actual.map(spans), expected, "one position: {context}");
        }
        let past_end = compiled.exec_heap(heap, id, subject.len() as u32 + 1);
        assert!(past_end.is_none());
    }
    true
}

#[test]
fn random_patterns_match_like_the_reference() {
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let mut heap = Heap::new();
    let mut valid = 0;
    for round in 0..4000 {
        let mut pattern = String::new();
        dice.pattern(2, &mut pattern);
        let subjects: Vec<Vec<u16>> = (0..5).map(|_| dice.subject()).collect();
        let bits = FLAGS[round % FLAGS.len()];
        valid += usize::from(compare(&mut heap, &pattern, bits, &subjects));
    }
    assert!(valid > 1500, "only {valid} patterns were valid");
}

#[test]
fn random_patterns_match_like_the_reference_at_one_position() {
    let mut dice = Dice(0x2545_f491_4f6c_dd1d);
    let mut heap = Heap::new();
    let (mut anchored, mut sticky) = (0, 0);
    for round in 0..3000 {
        let mut pattern = String::new();
        dice.pattern(2, &mut pattern);
        let mut bits = FLAGS[round % FLAGS.len()];
        match round % 4 {
            0 => pattern.insert(0, '^'),
            1 => pattern = format!("^(?:{pattern})"),
            2 => pattern = format!("^{pattern}|^{pattern}"),
            _ => bits |= Flags::STICKY,
        }
        let subjects: Vec<Vec<u16>> = (0..5).map(|_| dice.subject()).collect();
        if !compare(&mut heap, &pattern, bits, &subjects) {
            continue;
        }
        let units: Vec<u16> = pattern.encode_utf16().collect();
        let compiled = RegExpCache::new().compile(&units, Flags(bits));
        let used = compiled.expect("pattern").one_position.is_some();
        let group = if has(Flags(bits), Flags::STICKY) {
            &mut sticky
        } else {
            &mut anchored
        };
        *group += usize::from(used);
    }
    let enough = anchored > 500 && sticky > 500;
    assert!(enough, "only {anchored} anchored and {sticky} sticky");
}

#[test]
fn single_atoms_match_like_the_reference() {
    let mut heap = Heap::new();
    let subjects: Vec<Vec<u16>> = [ASCII, LATIN, WIDE]
        .iter()
        .flat_map(|units| [units.to_vec(), units.iter().rev().copied().collect()])
        .collect();
    for atom in ATOMS.iter().chain(ASSERTIONS) {
        for quantifier in ["", "?"] {
            for tail in ["", "a", "|b", "$"] {
                let pattern = format!("{atom}{quantifier}{tail}");
                for &bits in FLAGS {
                    compare(&mut heap, &pattern, bits, &subjects);
                }
            }
        }
    }
}

#[test]
fn long_subjects_match_like_the_reference() {
    let mut heap = Heap::new();
    let long = |tail: &str| -> Vec<u16> {
        let padding = "x yz\n".repeat(14);
        format!("{padding}{tail}{padding}").encode_utf16().collect()
    };
    let subjects = [
        long("Foo=bar; 12"),
        long("fo\u{f6}=\u{e9};"),
        long("\u{3c0}\u{1f600}=foo;"),
    ];
    let patterns = [
        "foo",
        "Foo",
        "fo+=",
        "=",
        ";|=",
        "[;=]",
        "[=;1\u{e9}]",
        "[;1=\u{e9}]",
        "\\d+",
        "^x",
        "^[xF]o",
        "\\s+$",
        "z$",
        "\\bfoo\\b",
        "(f|F)(o)(?:o|\u{f6})",
        "\\S*;$",
        "(?<==)\\S",
        "(?=;)",
        "[^xyz\\s]",
        "\u{3c0}",
        "q",
        "^\\s+|\\s+$",
        "(?:^|\\s)yz(?:\\s|$)",
        "\\n$",
        "$",
        "^",
        "x yz\\nx yz\\nF",
        "\u{1f600}",
    ];
    for pattern in patterns {
        for &bits in FLAGS {
            let valid = compare(&mut heap, pattern, bits, &subjects);
            // The v flag forbids a doubled `;;` or `==` in a class. regress also rejects `;=`,
            // so no matcher runs for those two patterns, before or after the change to views.
            let rejected = bits == Flags::UNICODE_SETS && matches!(pattern, "[;=]" | "[=;1\u{e9}]");
            assert_eq!(valid, !rejected, "/{pattern}/ {bits:#x}");
        }
    }
}

/// regress alone gets these wrong, so there is nothing to compare with. The expected values are
/// the ones V8 gives.
#[test]
fn surrogates_match_on_text_that_regress_misreads() {
    let mut heap = Heap::new();
    let mut spans_of = |pattern: &str, bits: u16, subject: &[u16], start: u32| {
        let units: Vec<u16> = pattern.encode_utf16().collect();
        let compiled = RegExpCache::new()
            .compile(&units, Flags(bits))
            .expect("pattern");
        let id = heap.strings.intern_utf16(subject);
        Some(compiled.exec_heap(&mut heap, id, start)?.range)
    };
    for text in [[0x62, 0x61], [0xe9, 0x61]] {
        assert_eq!(spans_of("\\ud83d?a", 0, &text, 0), Some(1..2));
        assert_eq!(spans_of("\\ud83d*$", 0, &text, 0), Some(2..2));
        assert_eq!(spans_of("(?:\\ud83d)?a", 0, &text, 0), Some(1..2));
        assert_eq!(spans_of("\\ud83d+a", 0, &text, 0), None);
    }
    let pairs = [0xd83d, 0xde00, 0xd83d, 0xde01];
    assert_eq!(spans_of(".", Flags::UNICODE, &pairs, 1), Some(0..2));
    assert_eq!(
        spans_of(".", Flags::UNICODE | Flags::STICKY, &pairs, 3),
        Some(2..4)
    );
    assert_eq!(spans_of("\\ude00", Flags::UNICODE, &pairs, 1), None);
    assert_eq!(spans_of("[^]*x", Flags::UNICODE, &pairs, 1), None);
    assert_eq!(spans_of(".", 0, &pairs, 1), Some(1..2));
}
