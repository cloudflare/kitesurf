// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::check;

#[test]
fn ascii_and_unicode_literal_case_folding() {
    check(
        r#"[/k/i.test('K'),/s/i.test('S'),/i/i.test('\u0131'),/\u03c3/i.test('\u03a3')].join()"#,
        "true,true,false,true",
    );
    check(
        r#"[/k/iu.test('\u212a'),/s/iu.test('\u017f'),/i/iu.test('\u0131'),/\u03c3/iu.test('\u03c2')].join()"#,
        "true,true,false,true",
    );
    check(
        r#"[/k/iv.test('\u212a'),/s/iv.test('\u017f'),/i/iv.test('\u0131'),/\u03c3/iv.test('\u03c2')].join()"#,
        "true,true,false,true",
    );
}

#[test]
fn character_class_range_and_ascii_icase_folding() {
    check(
        r#"[/[k]/i.test('K'),/[s]/i.test('S'),/[i]/i.test('\u0131'),/[r-z]/i.test('\u017f'),/[\u03c3]/i.test('\u03a3')].join()"#,
        "true,true,false,false,true",
    );
    check(
        r#"[/[k]/iu.test('\u212a'),/[s]/iu.test('\u017f'),/[i]/iu.test('\u0131'),/[r-z]/iu.test('\u017f'),/[\u03c3]/iu.test('\u03c2')].join()"#,
        "true,true,false,true,true",
    );
    check(
        r#"[/[k]/iv.test('\u212a'),/[s]/iv.test('\u017f'),/[i]/iv.test('\u0131'),/[r-z]/iv.test('\u017f'),/[\u03c3]/iv.test('\u03c2')].join()"#,
        "true,true,false,true,true",
    );
}

#[test]
fn optimizer_pass_gating_and_early_fail_preserves_captures() {
    check(
        r#"[/(?:[]|ab)/.exec('xxab')[0],/a(?:[]|b)/.exec('ab')[0],/a[]b/.test('ab')].join('|')"#,
        "ab|ab|false",
    );
    check(
        r#"var m=/(?:(x)[]|(y))/.exec('y');[m.length,m[0],m[1]===undefined,m[2]].join('|')"#,
        "3|y|true|y",
    );
    check(
        r#"var m=/(?:(a)[]|b)(c)/.exec('bc');[m.length,m[0],m[1]===undefined,m[2]].join('|')"#,
        "3|bc|true|c",
    );
    check(
        r#"[/(?:ab){2,3}/.exec('ababab')[0],/(?:ab){2,3}/.test('ab'),/(?:a){2,4}/.exec('aaa')[0],/a(?:){0}b(?=)c/.exec('abc')[0],/(?:[]|a){0}b/.exec('b')[0]].join('|')"#,
        "ababab|false|aaa|abc|b",
    );
    check(
        r#"/\b(?:ACTION|ADD|AFTER|ALTER|SELECT|WHERE)\b/i.exec('select x')[0]"#,
        "select",
    );
}

#[test]
fn named_groups_and_lookbehind_fast_path_guards() {
    check(
        r#"var m=/(a)(b)\1/.exec('aba');[m[0],m[1],m[2],m.groups===undefined].join('|')"#,
        "aba|a|b|true",
    );
    check(
        r#"var m=/(?<=a)(?!x)(\w+)/.exec('ab');[m[0],m[1],m.groups===undefined].join('|')"#,
        "b|b|true",
    );
    check(
        r#"var m=/(?<w>[a-z]+)-\k<w>/i.exec('Ab-aB');[m[0],m.groups.w].join('|')"#,
        "Ab-aB|Ab",
    );
    check(
        r#"var m=/(?:(?<x>a)|(?<x>b))\k<x>/.exec('bb');[m[0],m.groups.x].join('|')"#,
        "bb|b",
    );
}

#[test]
fn the_same_matches_with_and_without_the_optimizer() {
    const CASES: &[(&str, &[&str])] = &[
        ("a{0}b", &["b", "ab", "x"]),
        ("(?:ab){0}c", &["c", "abc", ""]),
        ("(?:a|b){0}", &["", "a", "b"]),
        ("x(?:y){0}z", &["xz", "xyz", "x"]),
        ("(?:ab){2,3}", &["ab", "abab", "ababab"]),
        ("(?:ab){2,3}?", &["ababab", "xabab", "ab"]),
        ("a{2,3}b", &["aab", "aaab", "aaaab"]),
        ("(?:a?){2,3}b", &["b", "aab", "ab"]),
        ("(?:a|b){2,3}c", &["abc", "aabc", "c"]),
        ("a(?:b(?:cd))e", &["abcde", "abcde", "xabcde"]),
        ("(?:a(?:b))(?:c(?:d))", &["abcd", "abxcd", "abcdabcd"]),
        ("(?:a(?:b(?:c))){2}", &["abcabc", "abc", "xxabcabc"]),
        ("((?:ab)(?:cd))", &["abcd", "ab", "xabcd"]),
        ("(?:)", &["", "a", "ab"]),
        ("a(?:)b", &["ab", "aab", "b"]),
        ("(?:){0}a", &["a", "aa", ""]),
        ("(?:|a)b", &["b", "ab", "aab"]),
        ("(?:a|)b", &["b", "ab", "aab"]),
        ("(?:a?){0,2}b", &["b", "ab", "aab"]),
        ("[]", &["", "a", "[]"]),
        ("a[]", &["a", "a[]", ""]),
        ("[]a", &["a", "[]a", ""]),
        ("a[]b", &["ab", "a[]b", "a"]),
        ("(?:[]|a)", &["a", "b", "aa"]),
        ("(?:a|[])", &["a", "b", "aa"]),
        ("[]*a", &["a", "aa", "b"]),
        ("(?:[]){2}a", &["a", "aa", "b"]),
        ("a[]|b", &["a", "b", "ab"]),
        ("(?:a[])b", &["ab", "b", "a"]),
        ("(?=a)a", &["a", "ba", "b"]),
        ("(?!a)b", &["b", "ab", "bb"]),
        ("(?<=a)b", &["ab", "b", "aab"]),
        ("(?<!a)b", &["b", "ab", "bb"]),
        ("(?=(a+))a\\1", &["aa", "aaa", "ab"]),
        ("(?<=a|ab)c", &["abc", "ac", "bc"]),
        ("a(?=b)", &["ab", "ac", "aab"]),
        ("a(?!b)", &["ac", "ab", "aa"]),
        ("(?:(x)[]|(y))", &["y", "x", "xy"]),
        ("(?:(a)[]|b)(c)", &["bc", "ac", "b"]),
        ("((a)|[])b", &["ab", "b", "aab"]),
        ("(?:a|(b)[])c", &["ac", "bc", "abc"]),
        ("(x)[]|y", &["y", "x", "xy"]),
        (
            "\\b(?:ACTION|ADD|AFTER|ALTER|SELECT|WHERE)\\b",
            &["ACTION x", "select", "WHERE"],
        ),
        ("foo|bar|baz|qux", &["bar", "quux", "foo baz"]),
        ("ab|a|abc", &["abc", "a", "ab"]),
        ("(?:red|green|blue)+", &["red", "greenblue", "yellow"]),
    ];
    for &(pattern, subjects) in CASES {
        for &subject in subjects {
            let optimized = optimizer_spans(pattern, subject, false);
            let plain = optimizer_spans(pattern, subject, true);
            assert_eq!(optimized, plain, "/{pattern}/ on {subject:?}");
        }
    }
}

fn optimizer_spans(
    pattern: &str,
    subject: &str,
    no_opt: bool,
) -> Vec<(regress::Range, Vec<Option<regress::Range>>)> {
    let flags = regress::Flags {
        no_opt,
        ..Default::default()
    };
    let regex = regress::Regex::with_flags(pattern, flags).expect(pattern);
    regex
        .find_iter(subject)
        .map(|found| (found.range, found.captures))
        .collect()
}
