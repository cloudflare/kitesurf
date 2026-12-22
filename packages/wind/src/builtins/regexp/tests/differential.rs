// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::ops::Range;

use crate::builtins::regexp_cache::{CompiledRegExp, RegExpCache, RegExpMatch, Steps};
use crate::heap::Heap;
use crate::parser::RegExpFlags as Flags;
use crate::string::TextView;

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

/// Matches with a program that knows nothing about its pattern. It tries every position and every
/// alternative, and it always reads units, so it has none of the shortcuts.
fn find(
    plain: &regress::Regex,
    flags: Flags,
    units: &[u16],
    start: usize,
) -> Option<regress::Match> {
    if has(flags, Flags::UNICODE | Flags::UNICODE_SETS) {
        return plain.find_from_utf16(units, start).next();
    }
    plain.find_from_ucs2(units, start).next()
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

fn reference(
    compiled: &CompiledRegExp,
    plain: &regress::Regex,
    units: &[u16],
    start: usize,
) -> Option<Spans> {
    let start = whole_pair(units, start, compiled.flags());
    let found = find(plain, compiled.flags(), units, start)?;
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
    let plain = compiled.regex.clone().without_hints();
    for subject in subjects {
        let id = heap.strings.intern_utf16(subject);
        for start in 0..=subject.len() {
            let expected = reference(&compiled, &plain, subject, start);
            let actual = compiled.exec_heap(heap, id, start as u32).map(spans);
            let context = format!("/{pattern}/ {bits:#x} on {subject:x?} from {start}");
            assert_eq!(actual, expected, "{context}");
            // An ASCII subject was read as bytes above. The same text in units has its own code.
            let mut steps = Steps::new(u64::MAX);
            let units = TextView::Wide(subject);
            let actual = compiled.exec_view(units, start as u32, &mut steps);
            assert_eq!(actual.map(spans), expected, "units: {context}");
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
    let mut valid = 0;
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
        valid += usize::from(compare(&mut heap, &pattern, bits, &subjects));
    }
    assert!(valid > 1000, "only {valid} patterns were valid");
}

/// Every one of these has a loop or an alternation whose way on depends on the next character,
/// also where the end of the text, a line end or a lookaround decides it.
const CHOICES: &[&str] = &[
    "a*b",
    "a*ab",
    "a+a",
    "[^b]*b",
    ".*b",
    ".*$",
    ".*\\n",
    "\\w+\\b",
    "\\w+\\W",
    "\\w*\\Bb",
    "(a*)(a*)b",
    "a{1,3}a",
    "a{2}a*b",
    "a{2,}?b",
    ".*?b",
    ".+?$",
    "[ab]*?b$",
    "a??b",
    "a*?$",
    "\\s*$",
    "^\\s*|\\s*$",
    "^\\s+|\\s+$",
    "$\\s*b",
    "a*^b",
    "a*(?:^b|b)",
    "(a)\\1*b",
    "(a*)\\1b",
    "a*\\1(b)",
    "(?=a*b)a",
    "(?!a*b)a",
    "(?=(a*))b?",
    "a*(?=b)",
    "a*(?!b)",
    "a*(?=$)",
    "(?<=a*)b",
    "(?<!b*)a",
    "(?<=(a+))b",
    "(?<=^a*)b",
    "(?<=a|\\s)b*",
    "(?<=(?=a)[ab])b",
    "a*(?<=aa)b?",
    "a*(?:b|$)",
    "(?:a|b|ab)*c?",
    "(?:ab|a)(?:c|b\\s)?",
    "(?:a|)b",
    "(?:|a)b",
    "(?:a|b|)$",
    "(a|b)*?b",
    "((a)|b)+?$",
    "(?:a?b?)*$",
    "(?:ab)*a",
    "(?:ab)*?a",
    "(?:ab){2,3}",
    "(?:ab){0}a",
    "(?:a|\\s)+b",
    "(\\s|a)+?b",
    "(?:^|\\s+)b(?:\\s|$)",
    "(^|[^a])b",
    "(?:(a)|(b)|\\s)*",
    "ab|a\\s|b",
    "aa|ab|b\\s",
    "(?:a+|b+)$",
    "[^\\s]+\\s",
    "[^]*a",
    "[]*a",
    "[^a]|$",
    "\u{e9}+|a",
    "\u{e9}*a",
    "\u{3c0}*a",
    "\u{3c0}+?b",
    "\u{1f600}+a",
    "\u{1f600}*?$",
    "\\ud83d*a",
    "[\\ud83d]?\\ude00",
    "[^\u{3c0}]*b",
    "[a\u{3c0}]+b",
    "(?:\u{3c0}|a)*b",
    "(?:\u{e9}|\u{3c0}|b)a",
];

#[test]
fn choices_match_like_the_reference() {
    let mut dice = Dice(0x6a09_e667_f3bc_c908);
    let mut heap = Heap::new();
    let tight: &[u16] = &[0x61, 0x61, 0x61, 0x62, 0x62, 0x20, 0x0a];
    let mixed: &[u16] = &[0x61, 0x61, 0x62, 0x20, 0xe9, 0x3c0, 0x2028, 0xd83d, 0xde00];
    for pattern in CHOICES {
        for &bits in FLAGS {
            let subjects: Vec<Vec<u16>> = (0..12)
                .map(|round| {
                    let alphabet = if round % 3 == 0 { mixed } else { tight };
                    (0..=round).map(|_| dice.pick(alphabet)).collect()
                })
                .collect();
            let valid = compare(&mut heap, pattern, bits, &subjects);
            let unicode = has(Flags(bits), Flags::UNICODE | Flags::UNICODE_SETS);
            assert!(valid || unicode, "/{pattern}/ {bits:#x}");
        }
    }
}

/// The patterns that Octane RegExp runs most, on the texts it runs them on.
const OCTANE: &[&str] = &[
    r"^ba",
    r"(((\w+):\/\/)([^\/:]*)(:(\d+))?)?([^#?]*)(\?([^#]*))?(#(.*))?",
    r"=",
    r"^\s*(\S*(\s+\S+)*)\s*$",
    r"\s+",
    r"^\s*|\s*$",
    r"\bQBZPbageby_cynprubyqre\b",
    r"\?[\w\W]*(sevraqvq|punaaryvq|tebhcvq)=([^\&\?#]*)",
    r"qqqq|qqq|qq|q|ZZZZ|ZZZ|ZZ|Z|llll|ll|l|uu|u|UU|U|zz|z|ff|f|gg|g|sss|ss|s|mmm|mm|m",
    r"^[\s\xa0]+|[\s\xa0]+$",
    r"(\d*)(\D*)",
    r"(?:^|\s+)ba(?:\s+|$)",
    r"(^|\s)lhv\-h(\s|$)",
    r"(-[a-z])",
    r#"(^|[^\\])\"\\\/Qngr\((-?[0-9]+)\)\\\/\""#,
    r"%2S",
    r"\s?;\s?",
    r"JroXvg\/(\S+)",
    r"ybnqrq|pbzcyrgr",
    r"TNQP=([^;]*)",
    r"(?:^|;)\s*sevraqfgre_ynat=([^;]*)",
    r"([a-zA-Z]|\s)+",
    r"(\s)+e",
    r"[+, ]",
    r"%\w?$",
    r"(?:ZFVR.(\d+\.\d+))|(?:(?:Sversbk|TenaCnenqvfb|Vprjrnfry).(\d+\.\d+))|(?:Bcren.(\d+\.\d+))",
    r"^(?:(?:[^:\/?#]+):)?(?:\/\/(?:[^\/?#]*))?([^?#]*)(?:\?([^#]*))?(?:#(.*))?",
    r"-\D",
    r"\W",
    r"\s*([+>~\s])\s*([a-zA-Z#.*:\[])",
    r"^(\w+|\*)$",
    r"^[^<]*(<(.|\s)+>)[^>]*$|^#(\w+)$",
    r"\b[a-z]",
    r"uggcf?:\/\/([^\/]+\.)?snprobbx\.pbz\/",
];

#[test]
fn octane_patterns_match_like_the_reference() {
    let mut heap = Heap::new();
    let subjects: Vec<Vec<u16>> = [
        "",
        "pyvpx",
        "  ba 12 ",
        "#Ybtva_rznvy",
        "qqqq, ZZZ q, llll",
        "528.9 lhv-h",
        "uggc://jjj.snprobbx.pbz:80/ybtva.cuc?tebhcvq=7&n#o",
        "vachggrkg QBZPbageby_cynprubyqre\n",
        "TNQP=n; sevraqfgre_ynat=ra;x\u{e9}%2S",
        "<n>\u{3c0} JroXvg/528.9 (\u{1f600}) ZFVR 6.0",
        "\\\"\\/Qngr(-1234)\\/\"",
    ]
    .iter()
    .map(|text| text.encode_utf16().collect())
    .collect();
    for pattern in OCTANE {
        for &bits in FLAGS {
            compare(&mut heap, pattern, bits, &subjects);
        }
    }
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

/// A pattern can repeat a character that the text cannot hold, which then matches zero times. The
/// expected values are the ones V8 gives.
#[test]
fn surrogates_match_in_every_kind_of_text() {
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
