// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::vec::Vec;

use super::check;
use crate::builtins::regexp_cache::CompiledRegExp;
use crate::parser::RegExpFlags as Flags;

/// The code units each class matches under the `i` flag, as V8 reports them. The long s (17f)
/// and the Kelvin sign (212a) equal `s` and `k` under the `u` flag only.
const CLASSES: &[(&str, &str)] = &[
    (r"\w", "30-39 41-5a 5f 61-7a"),
    (r"\W", "0-2f 3a-40 5b-5e 60 7b-ffff"),
    (r"[\w]", "30-39 41-5a 5f 61-7a"),
    (r"[^\w]", "0-2f 3a-40 5b-5e 60 7b-ffff"),
    (r"[\W]", "0-2f 3a-40 5b-5e 60 7b-ffff"),
    (r"[^\W]", "30-39 41-5a 5f 61-7a"),
    (r"[\W_]", "0-2f 3a-40 5b-60 7b-ffff"),
    (r"[^\W_]", "30-39 41-5a 61-7a"),
    (r"[\Wk]", "0-2f 3a-40 4b 5b-5e 60 6b 7b-ffff"),
    (r"[\w-]", "2d 30-39 41-5a 5f 61-7a"),
    (r"[a-z]", "41-5a 61-7a"),
    (r"[^a-z]", "0-40 5b-60 7b-ffff"),
    (r"[A-s]", "41-7a"),
    (r"[-k]", "2d 4b 6b"),
    (r"[k-]", "2d 4b 6b"),
    (r"[^-s]", "0-2c 2e-52 54-72 74-ffff"),
    (r"[+--k]", "2b-2d 4b 6b"),
    (r"[\x41-\u005a]", "41-5a 61-7a"),
    (r"[\]s\-]", "2d 53 5d 73"),
    (r"[a-\w]", "2d 30-39 41-5a 5f 61-7a"),
    (r"[S\d]", "30-39 53 73"),
    (r"[\s\S]", "0-ffff"),
    (r"[]", ""),
    (r"[_-k]", "41-4b 5f-6b"),
];

#[test]
fn classes_match_the_same_units_as_in_v8() {
    let every_unit: Vec<u16> = (0..=u16::MAX).collect();
    for &(pattern, expected) in CLASSES {
        let units: Vec<u16> = pattern.encode_utf16().collect();
        let compiled = CompiledRegExp::compile_with(&units, Flags(Flags::IGNORE_CASE), Vec::new());
        let compiled = compiled.expect(pattern);
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for found in compiled.regex.find_from_ucs2(&every_unit, 0) {
            let at = found.range.start;
            match ranges.last_mut() {
                Some((_, last)) if *last + 1 == at => *last = at,
                _ => ranges.push((at, at)),
            }
        }
        let text = ranges.iter().map(|&(first, last)| match first == last {
            true => format!("{first:x}"),
            false => format!("{first:x}-{last:x}"),
        });
        assert_eq!(text.collect::<Vec<_>>().join(" "), expected, "/{pattern}/i");
    }
}

#[test]
fn classes_keep_their_place_in_a_pattern() {
    check("'Task List: k_s'.replace(/[\\W_]+/gi,'-')", "Task-List-k-s");
    check(
        "'ask \\u017f\\u212a'.replace(/\\w/gi,'.')",
        "... \u{17f}\u{212a}",
    );
    check("/[^\\W_]+/i.exec('sky\\u212a')[0]", "sky");
    check(
        "/(\\w+)\\s([a-c]{2})(?<n>[^\\w])\\2/i.exec('Ab BC-bc').slice(1).join('|')",
        "Ab|BC|-",
    );
    check(
        "[/\\[\\W]/i.test('[W]'),/[\\\\W]/i.test('w'),/\\\\W/i.test('\\\\w')].join()",
        "false,true,true",
    );
    check(
        "[/[\\u212a]/i.test('k'),/[\\u00e9]/i.test('\\xc9'),/[x\\u00e9]/i.test('X')].join()",
        "false,true,true",
    );
    check(
        "[/\\W/iu.test('\\u017f'),/\\w/iu.test('\\u212a'),/[a-z]/iu.test('\\u017f')].join()",
        "false,true,true",
    );
    check(
        "[/[\\u212a]/i.test('\\u212a'),/[\\u017fx]/i.test('S'),/[\\u017fx]/i.test('X')].join()",
        "true,false,true",
    );
    check(
        "[/(?-i:[ab])c/i.test('AC'),/(?-i:[ab])c/i.test('aC'),/(?i:[ab])c/.test('Ac')].join()",
        "false,true,true",
    );
    check("var r=/[\\W_]/i;r.source+r.flags", "[\\W_]i");
    check(
        "try{new RegExp('[z-a]','i')}catch(e){e.name}",
        "SyntaxError",
    );
    check("try{new RegExp('[a','i')}catch(e){e.name}", "SyntaxError");
}

/// One digit for each character of the list, with the flags `iu`, `iv`, `i` and `u`. The rows are
/// those of V8 15.9.
#[test]
fn negated_classes_match_what_v8_matches_with_each_flag() {
    let cases = [
        (
            r"[\W_]",
            [
                "000000000111",
                "000000000111",
                "110000000111",
                "110000000111",
            ],
        ),
        (
            r"[^\W_]",
            [
                "111111111000",
                "111111111000",
                "001111111000",
                "001111111000",
            ],
        ),
        (
            r"[\W]",
            [
                "000000000011",
                "000000000011",
                "110000000011",
                "110000000011",
            ],
        ),
        (
            r"[^\W]",
            [
                "111111111100",
                "111111111100",
                "001111111100",
                "001111111100",
            ],
        ),
        (
            r"[\W\d]",
            [
                "000000001011",
                "000000001011",
                "110000001011",
                "110000001011",
            ],
        ),
        (
            r"[^\W\d]",
            [
                "111111110100",
                "111111110100",
                "001111110100",
                "001111110100",
            ],
        ),
        (
            r"[^\w]",
            [
                "000000000011",
                "000000000011",
                "110000000011",
                "110000000011",
            ],
        ),
        (
            r"[\Wa]",
            [
                "000000100011",
                "000000100011",
                "110000100011",
                "110000100011",
            ],
        ),
        (
            r"[^\Wa]",
            [
                "111111011100",
                "111111011100",
                "001111011100",
                "001111011100",
            ],
        ),
        (
            r"[\W\w]",
            [
                "111111111111",
                "111111111111",
                "111111111111",
                "111111111111",
            ],
        ),
        (
            r"[^\W\w]",
            [
                "000000000000",
                "000000000000",
                "000000000000",
                "000000000000",
            ],
        ),
        (
            r"\W",
            [
                "000000000011",
                "000000000011",
                "110000000011",
                "110000000011",
            ],
        ),
        (
            r"(?i:[\W_])",
            [
                "000000000111",
                "000000000111",
                "110000000111",
                "000000000111",
            ],
        ),
        (
            r"[\D_]",
            [
                "111111110111",
                "111111110111",
                "111111110111",
                "111111110111",
            ],
        ),
        (
            r"[\S_]",
            [
                "111111111111",
                "111111111111",
                "111111111111",
                "111111111111",
            ],
        ),
    ];
    for (pattern, expected) in cases {
        let pattern = pattern.replace('\\', "\\\\");
        check(
            &format!(
                "['iu','iv','i','u'].map(f=>['\\u017f','\\u212a','s','S','k','K','a','Z','5','_','-',\
                 '\\u00e9'].map(c=>+new RegExp('^{pattern}$',f).test(c)).join('')).join()"
            ),
            &expected.join(","),
        );
    }
}

#[test]
fn modifiers_only_matter_when_they_change_i_and_class_brackets_are_literals() {
    check("/(?m:a)\\w/i.test('a\\u017f')", "false");
    check("/(?m:a)\\w/i.test('ab')", "true");
    check("/(?s:a)\\w/i.test('a\\u017f')", "false");
    check("/[a[\\w]]/i.test('[')", "false");
    check("/[a[\\w]]/i.test('a]')", "true");
    check("/[\\W_]/i.test('\\u017f')", "true");
    check("/^[a[\\w]$/iu.test('[')", "true");
    check("/^[a[\\w]$/iu.test('w')", "true");
}
