// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::ops::Range;

use crate::builtins::regexp_cache::{CompiledRegExp, RegExpMatch};
use crate::heap::Heap;
use crate::parser::RegExpFlags as Flags;

const ATOMS: &[&str] = &[
    "a", "b", "A", "k", "s", "1", "-", "\u{e9}", "\u{b5}", "\u{3c0}", "\u{1f600}", ".", "\\d", "\\D",
    "\\w", "\\W", "\\s", "\\S", "\\n", "\\t", "\\0", "\\x61", "\\u0061", "\\u{61}", "\\u{1f600}",
    "\\ud83d", "\\ude00", "\\ud83d\\ude00", "\\.", "\\/", "\\-", "\\1", "\\2", "\\k<n>", "\\cJ", "\\e",
    "{", "}", "]", "x{,2}", "[ab]", "[^a]", "[a-f]", "[^\\w]", "[\\W]", "[\\s\\S]", "[]", "[^]",
    "[\u{e0}-\u{fc}]", "[^\u{e9}]", "[\\d-x]", "[\\b]", "[K-k]", "[\u{3b1}-\u{3c9}]", "[\u{1f600}]",
    "[\\ud83d]", "[-a]", "[a-]", "[\\]]", "[\\x00-\\x7f]", "[[a]b]", "\\p{L}", "[^\\p{L}]",
];
const ASSERTIONS: &[&str] = &["^", "$", "\\b", "\\B"];
const GROUPS: &[&str] = &["(", "(", "(?:", "(?=", "(?!", "(?<=", "(?<!", "(?<n>"];
const QUANTIFIERS: &[&str] = &[
    "", "", "", "*", "+", "?", "*?", "+?", "??", "{0}", "{1}", "{2}", "{0,1}", "{1,2}", "{2,}?",
];
const BOUNDED: &[&str] = &["", "", "?", "??", "{0}", "{2}", "{1,2}"];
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
    0x61, 0x61, 0x62, 0x41, 0x4b, 0x6b, 0x73, 0x53, 0x31, 0x5f, 0x20, 0x0a, 0x2d, 0x2e, 0x2f, 0x7b, 0,
];
const LATIN: &[u16] = &[0x61, 0x62, 0x41, 0x20, 0x31, 0xe9, 0xc9, 0xb5, 0xff, 0xa0, 0xdf];
const WIDE: &[u16] = &[
    0x61, 0x62, 0x6b, 0x20, 0xe9, 0x17f, 0x212a, 0x3c0, 0x3bc, 0x2028, 0xd83d, 0xde00, 0xd83d, 0xde00,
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
                // Neither matcher has a step budget here, so stars must not nest three deep.
                // Two levels stay cheap on subjects this short.
                if depth > 1 {
                    return out.push_str(self.pick(BOUNDED));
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

/// The matcher as it was before subjects became views: Latin-1 text went through UTF-8, and its
/// byte offsets were translated back afterwards.
struct Reference {
    regex: regress::Regex,
    flags: Flags,
}

impl Reference {
    fn new(pattern: &str, flags: Flags) -> Option<Self> {
        let has = |bit: u16| flags.0 & bit != 0;
        let unicode = has(Flags::UNICODE | Flags::UNICODE_SETS);
        let options = regress::Flags {
            icase: has(Flags::IGNORE_CASE),
            multiline: has(Flags::MULTILINE),
            dot_all: has(Flags::DOT_ALL),
            no_opt: false,
            unicode,
            unicode_sets: has(Flags::UNICODE_SETS),
        };
        let points: Vec<u32> = if unicode {
            pattern.chars().map(u32::from).collect()
        } else {
            pattern.encode_utf16().map(u32::from).collect()
        };
        let regex = regress::Regex::from_unicode(points.into_iter(), options).ok()?;
        Some(Self { regex, flags })
    }

    fn find(&self, units: &[u16], start: usize, as_text: bool) -> Option<regress::Match> {
        if as_text {
            let text = String::from_utf16_lossy(units);
            let index = |byte: usize| text[..byte].chars().count();
            let from = text.char_indices().nth(start).map_or(text.len(), |(byte, _)| byte);
            let mut found = self.regex.find_from(&text, from).next()?;
            let captures = found.captures.iter_mut().flatten();
            for range in captures.chain([&mut found.range]) {
                *range = index(range.start)..index(range.end);
            }
            return Some(found);
        }
        if self.flags.0 & (Flags::UNICODE | Flags::UNICODE_SETS) != 0 {
            return self.regex.find_from_utf16(units, start).next();
        }
        self.regex.find_from_ucs2(units, start).next()
    }

    fn exec(&self, units: &[u16], start: usize, as_text: bool) -> Option<Spans> {
        let found = self.find(units, start, as_text)?;
        if self.flags.0 & Flags::STICKY != 0 && found.range.start != start {
            return None;
        }
        let narrow = |range: Range<usize>| range.start as u32..range.end as u32;
        let captures = found.captures.into_iter();
        Some((
            narrow(found.range),
            captures.map(|capture| capture.map(narrow)).collect(),
        ))
    }
}

type Spans = (Range<u32>, Vec<Option<Range<u32>>>);

fn spans(matched: RegExpMatch) -> Spans {
    if let Some(indices) = &matched.indices {
        assert_eq!(indices[0], Some(matched.range.clone()));
        assert_eq!(indices[1..], matched.captures);
    }
    (matched.range, matched.captures)
}

/// regress fails a repeated surrogate on UTF-8 text even where zero repetitions would match, so
/// Latin-1 subjects compare such patterns with its UTF-16 matcher, which gets them right.
fn reads_as_text(pattern: &str, units: &[u16]) -> bool {
    units.iter().all(|&unit| unit < 0x80)
        || (units.iter().all(|&unit| unit <= 0xff) && !pattern.contains("\\ud"))
}

fn compare(heap: &mut Heap, pattern: &str, bits: u16, subjects: &[Vec<u16>]) -> bool {
    let flags = Flags(bits);
    let units: Vec<u16> = pattern.encode_utf16().collect();
    let reference = Reference::new(pattern, flags);
    let compiled = CompiledRegExp::compile(&units, flags);
    assert_eq!(reference.is_some(), compiled.is_ok(), "/{pattern}/ {bits:#x}");
    let (Some(reference), Ok(compiled)) = (reference, compiled) else {
        return false;
    };
    for subject in subjects {
        let id = heap.strings.intern_utf16(subject);
        let as_text = reads_as_text(pattern, subject);
        for start in 0..=subject.len() {
            let expected = reference.exec(subject, start, as_text);
            let actual = compiled.exec_heap(heap, id, start as u32).map(spans);
            assert_eq!(
                actual, expected,
                "/{pattern}/ {bits:#x} on {subject:x?} from {start}"
            );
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
        eprintln!("TRACE {round} {bits:#x} /{pattern}/ {subjects:x?}");
        valid += usize::from(compare(&mut heap, &pattern, bits, &subjects));
    }
    assert!(valid > 1500, "only {valid} patterns were valid");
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
        let padding = "x yz\n".repeat(40);
        format!("{padding}{tail}{padding}").encode_utf16().collect()
    };
    let subjects = [long("Foo=bar; 12"), long("fo\u{f6}=\u{e9};"), long("\u{3c0}\u{1f600}=foo;")];
    let patterns = [
        "foo", "Foo", "fo+=", "=", ";|=", "[;=]", "[=;1\u{e9}]", "\\d+", "^x", "^[xF]o", "\\s+$", "z$",
        "\\bfoo\\b", "(f|F)(o)(?:o|\u{f6})", "\\S*;$", "(?<==)\\S", "(?=;)", "[^xyz\\s]", "\u{3c0}", "q",
        "^\\s+|\\s+$", "(?:^|\\s)yz(?:\\s|$)", "\\n$", "$", "^", "x yz\\nx yz\\nF", "\u{1f600}",
    ];
    for pattern in patterns {
        for &bits in FLAGS {
            assert!(compare(&mut heap, pattern, bits, &subjects), "/{pattern}/");
        }
    }
}
