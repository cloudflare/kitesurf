// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;

use super::{check, eval, text};
use crate::builtins::regexp_cache::take_steps_spent;
use crate::realm::Realm;

/// Runs a script, checks its result and returns the steps its searches took.
fn spent(source: &str, result: &str) -> u64 {
    let mut realm = Realm::new().expect("realm");
    take_steps_spent();
    let value = eval(&mut realm, &format!("String({source})"));
    let steps = take_steps_spent();
    assert_eq!(text(&realm.vm, value), result, "{source}");
    steps
}

/// The steps for a search in a long text, and in one that is a hundred times shorter.
fn long_and_short(source: &str, result: &str) -> (u64, u64) {
    let with = |length: &str| spent(&source.replace("TEXT", length), result);
    (with("'a'.repeat(5000)"), with("'a'.repeat(50)"))
}

#[test]
fn split_takes_linear_time() {
    for separator in [
        "/,/",
        "/,/u",
        "/.b/",
        "/(b)\\1/",
        "/(?<q>b)\\k<q>/",
        "/(['\"]).*?\\1/",
        "/(b)\\2/",
        "/a*b/",
    ] {
        for unit in ["a", "\\u03c0"] {
            let of = |length: u64| {
                let source = format!("'{unit}'.repeat({length}).split({separator}).length");
                spent(&source, "1")
            };
            let (short, long) = (of(500), of(2000));
            // The loop of the last pattern reads the rest of the text at each position.
            let growth = if separator == "/a*b/" && unit == "a" {
                16
            } else {
                4
            };
            assert!(long <= growth * short + 4, "{separator}: {short} {long}");
        }
    }
    assert!(spent("'a'.repeat(1000).split(/(a)\\1b/).length", "1") >= 1000);
    let skipped = spent("'a'.repeat(1000).split(/.b/).length", "1");
    assert!((120..400).contains(&skipped), "/.b/: {skipped}");
}

#[test]
fn a_sticky_match_does_not_read_ahead() {
    for pattern in [
        "/b/y",
        "/ab/y",
        "/a.{0,3}b/y",
        "/[^]?b/y",
        "/(?:b|)b/y",
        "/\\bb/y",
    ] {
        let (long, short) = long_and_short(&format!("{pattern}.test(TEXT)"), "false");
        assert_eq!(long, short, "{pattern}");
    }
    assert_eq!(spent("/b/y.test('a'.repeat(5000)+'b')", "false"), 0);
    let tokens = "(function(){var s='ab  '.repeat(1000),r=/\\w+|\\s\\s/y,n=0;\
        while(r.lastIndex<3900&&r.test(s))n++;return n+' '+r.lastIndex})()";
    assert!(spent(tokens, "1950 3900") <= 2 * 1950);
}

/// At any later position this takes exponential time, in V8 as well. It must fail at the first.
#[test]
fn a_sticky_pattern_with_a_named_reference_does_not_read_ahead() {
    let source = "/(?!\\B(?:.{1,2}[^]?)+?(b{1,2}[a-f])+?)(?<n>[\\]]$|\\k<n>1{2})/y\
        .exec('1\\xff,'+'~'.repeat(70))";
    assert!(spent(source, "null") < 100);
}

#[test]
fn an_anchored_pattern_is_tried_at_the_start_only() {
    for pattern in [
        "/^zz/",
        "/^ab/",
        "/^zz|^b/",
        "/^(?:z|b)[|]/",
        "/^[^a]/i",
        "/^[^b]b/i",
        "/^\\|/v",
        "/^[[z]\\|]/v",
        "/(?:^a|(?:^)(?=a))b/",
        "/^(z)\\1/",
        "/^(a)(b)?\\2z/",
        "/^(?<n>z)\\k<n>/",
        "/^(?:(?<n>z)|(?<m>b))\\k<n>/",
        "/^\\k<n>(?<n>z)/",
        "/^\\kz/",
        "/^\\1/",
        "/^(z)\\2/",
        "/^(z)\\12/",
        "/^z\\8/",
    ] {
        let (long, short) = long_and_short(&format!("{pattern}.test(TEXT)"), "false");
        assert_eq!(long, short, "{pattern}");
    }
    // These can match later in a text, so they have to look at all of it.
    for pattern in ["/^zz|b/", "/b|^zz/", "/^zz/m", "/(?:^z|b)/", "/(?:^|b)b/"] {
        let (long, short) = long_and_short(&format!("{pattern}.test(TEXT)"), "false");
        assert!(long > short, "{pattern}");
    }
    let resumed = "(function(){var r=/^a/g;r.lastIndex=3;return r.test(TEXT)+' '+r.lastIndex})()";
    assert_eq!(long_and_short(resumed, "false 0"), (0, 0));
    assert_eq!(
        spent("'a'.repeat(5000).replace(/^a/g,'').length", "4999"),
        0
    );
}

/// Passing over text costs a step for eight characters, and trying to match at each of them would
/// cost at least one step for every character.
#[test]
fn loops_stop_only_where_the_rest_can_match() {
    for pattern in [
        "/^.*b/",
        "/^.*?b/",
        "/^a+:/",
        "/^a+?:/",
        "/^[^b]*b/",
        "/^(?:a*)(?:b|c)/",
        "/^(a*)$b/",
        "/^a{2,}?[b-z]/",
        "/b.*/",
        "/[b-z]a/",
        "/bcd/",
        "/.b/",
        "/(^|[^\\\\:])\\/\\/.*/",
        "/[a-z][A-Z]|[A-Z]{2}[a-z]|[0-9][a-zA-Z]|[a-zA-Z][0-9]|[^a-zA-Z0-9 ]/",
    ] {
        let steps = spent(&format!("{pattern}.test('a'.repeat(8000))"), "false");
        assert!((1000..4000).contains(&steps), "{pattern}: {steps}");
    }
}

/// A search that stops at the first position must report the same as one that goes on. The
/// expected values are the ones V8 gives.
#[test]
fn searches_at_one_position_report_every_group() {
    let padded = |source: &str, expected: &str| {
        check(&format!("var P='-'.repeat(200);{source}"), expected);
    };
    padded(
        "var m=/^(a)(?<n>b)?/d.exec('ac'+P);[m.length,m[1],m[2],Object.keys(m.groups),\
         m.indices.length,Object.keys(m.indices.groups),Object.keys(m)].join('|')",
        "3|a||n|3|n|0,1,2,index,input,groups,indices",
    );
    padded(
        "var r=/(a)|(b)/y;r.exec('b'+P);var a=[RegExp.$1,RegExp.$2,RegExp.$3,RegExp.lastParen,r.lastIndex];\
         r.lastIndex=0;a.push(r.exec('cab'+P),r.lastIndex,RegExp.$2,RegExp.lastMatch);a.join('|')",
        "|b||b|1||0|b|b",
    );
    padded(
        "('ab'+P).replace(/^(a)/,'[$1$2$3]').slice(0,9)",
        "[a$2$3]b-",
    );
    padded(
        "var n;('ab'+P).replace(/^(a)/,function(){n=arguments.length});n",
        "4",
    );
    padded(
        "('a,b'+P).split(/(,)/).map(function(s){return s.length}).join()",
        "1,1,201",
    );
    padded(
        "JSON.stringify((','+P).split(/(x)|,/).slice(0,2))",
        "[\"\",null]",
    );
    padded(
        "var r=/^/g;[(P+'a').match(r).length,r.lastIndex,/^/y.exec(P).length].join()",
        "1,0,1",
    );
}

#[test]
fn references_match_the_same_text_at_one_position() {
    check(
        "var P='-'.repeat(200);/^(['\"])(.*?)\\1/.exec('\"it\\'s\" '+P)[2]",
        "it's",
    );
    check(
        "var P='-'.repeat(200);var r=/(?<n>\\w)\\k<n>/y;r.lastIndex=1;\
         [r.exec('abba'+P)[0],r.lastIndex,r.exec('abba'+P),r.lastIndex].join('|')",
        "bb|3||0",
    );
    check(
        "var P='-'.repeat(200);/^(?:(a)|b)\\1c/.exec('bc'+P).length",
        "2",
    );
    check(
        "var P='-'.repeat(200);('\"a\"x\\'b\\''+P).split(/(['\"]).\\1/).slice(0,4).join('|')",
        "|\"|x|'",
    );
}

#[test]
fn an_octal_escape_does_not_become_a_reference() {
    check(
        "var P='-'.repeat(200);/\\1/y.exec('\\x01'+P)[0].length",
        "1",
    );
    check("var P='-'.repeat(200);/^\\1/.test(P)", "false");
    check(
        "var P='-'.repeat(200);/^(a)\\2/.exec('a\\x02'+P)[0].length",
        "2",
    );
}
