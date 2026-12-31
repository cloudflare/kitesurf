// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Quantifiers around something that can match nothing. A round that is not required and matches
//! nothing fails, and required rounds may match nothing as often as the pattern says.

use alloc::format;

use crate::Engine;

/// Runs each pattern with little fuel, so none of them can end because it is spent.
fn check(cases: &[(&str, &str, &str)]) {
    for (pattern, text, expected) in cases {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(200_000);
        let source =
            format!("const m = {pattern}.exec('{text}'); JSON.stringify(m) + (m ? m.index : '')");
        let result = engine.eval_script(&source);
        assert_eq!(result.as_deref(), Ok(*expected), "{pattern} on {text}");
    }
}

#[test]
fn optional_rounds_that_match_nothing_fail() {
    check(&[
        ("/(?:(?:a?|b)?){2}c/", "aab", "null"),
        ("/(?:(?:a?|b)?){2}c/", "abc", r#"["abc"]0"#),
        ("/(?:a?)*?b/", "aab", r#"["aab"]0"#),
        ("/(?:a*?)*?b/", "aab", r#"["aab"]0"#),
        ("/(?:a*?){2,}?b/", "ab", r#"["ab"]0"#),
        ("/(a*)*/", "b", r#"["",null]0"#),
        ("/(a*)+/", "b", r#"["",""]0"#),
        (
            "/(z)((a+)?(b+)?(c))*/",
            "zaacbbbcac",
            r#"["zaacbbbcac","z","ac","a",null,"c"]0"#,
        ),
        ("/(?:()|a)*b/", "aab", r#"["aab",null]0"#),
        ("/(?:()|a)+b/", "aab", r#"["aab",null]0"#),
        ("/(?:a|())*?b/", "aab", r#"["aab",null]0"#),
        ("/(?:()|()|a){2,3}b/", "aaab", r#"["aaab",null,null]0"#),
    ]);
}

#[test]
fn the_rule_holds_inside_assertions_and_around_references() {
    check(&[
        ("/(?=(a*))*a/", "aa", r#"["a",null]0"#),
        ("/(?=(a?)){3}\\1b/", "ab", r#"["ab","a"]0"#),
        ("/(?=(?:(a?)*)*)a\\1/", "aa", r#"["aa","a"]0"#),
        ("/(?<=(?:a?)*)b/", "aab", r#"["b"]2"#),
        ("/(?<=(a?){3})b/", "aab", r#"["b",""]2"#),
        ("/(?<=(?:(?:a?|b)?){2})c/", "abc", r#"["c"]2"#),
        ("/(?<!(?:a?)*)b/", "ab", "null"),
        ("/(?<=(a*)*?)b/", "aab", r#"["b",null]2"#),
        ("/(a?)(?:\\1)*b/", "aab", r#"["aab","a"]0"#),
        ("/(?:(a?)\\1)*b/", "aaab", r#"["aab","a"]1"#),
        ("/(?:\\1(a?))*b/", "aab", r#"["aab","a"]0"#),
        ("/(\\2)*(a?)*b/", "ab", r#"["ab",null,"a"]0"#),
    ]);
}

#[test]
fn a_pattern_can_require_any_number_of_empty_rounds() {
    check(&[
        ("/(?:){1000000000}a/", "a", r#"["a"]0"#),
        ("/(?:a?){1000000}b/", "aab", r#"["aab"]0"#),
        ("/(?:a?){1000000}$/", "aa", r#"["aa"]0"#),
        ("/(?:(a?)){100000}b/", "aab", r#"["aab",""]0"#),
        ("/(?:(?:a?|b)?){3000}x/", "abab", "null"),
        ("/(?:a??){100000}b/", "aab", r#"["aab"]0"#),
        ("/(?:a?){100000,}?b/", "aab", r#"["aab"]0"#),
        ("/(?<=(?:a?){100000})b/", "aab", r#"["b"]2"#),
        ("/(?=(?:(a?)){100000})a/", "aa", r#"["a",""]0"#),
        ("/(?:\\b){100000}a/", "a", r#"["a"]0"#),
        ("/(?:^){100000,}a/", "ba", "null"),
        ("/(?:(a)|b?){100000}$/", "ab", r#"["ab",null]0"#),
    ]);
}

/// These run in the engine for duplicate group names.
#[test]
fn patterns_with_duplicate_names_follow_the_same_rule() {
    check(&[
        (
            "/(?:(?<x>a)|(?<x>b))\\k<x>(?:a?)*c/",
            "aaaac",
            r#"["aaaac","a",null]0"#,
        ),
        (
            "/(?:(?:(?<x>a?)|(?<x>b))*\\k<x>)c/",
            "aabbc",
            r#"["aabbc",null,"b"]0"#,
        ),
        (
            "/(?:(?<x>)|(?<x>a))*\\k<x>b/",
            "aab",
            r#"["aab",null,"a"]0"#,
        ),
        ("/(?:(?<x>a)|(?<x>))*?\\k<x>$/", "aa", r#"["aa","a",null]0"#),
        (
            "/(?:(?<x>a*)|(?<x>b))+\\k<x>c/",
            "aabbc",
            r#"["aabbc",null,"b"]0"#,
        ),
        (
            "/(?:(?<x>a?)|(?<x>b)){2,4}\\k<x>c/",
            "abbac",
            r#"["ac","",null]3"#,
        ),
        ("/(?:(?<x>a?)|(?<x>b))??\\k<x>$/", "a", r#"["",null,null]1"#),
        ("/(?:(?<x>a?)|(?<x>b))?\\k<x>/", "b", r#"["",null,null]0"#),
        (
            "/(?:(?<x>)|(?<x>a)){0,3}\\k<x>a/",
            "aaa",
            r#"["aaa",null,"a"]0"#,
        ),
        (
            "/(?:(?:(?<x>a)|(?<x>b)|)*)*\\k<x>c/",
            "abbc",
            r#"["abbc",null,"b"]0"#,
        ),
    ]);
}
