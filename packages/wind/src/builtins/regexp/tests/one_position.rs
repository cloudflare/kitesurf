// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{check, eval, text};
use crate::builtins::regexp_cache::{WORTH_COMPILING, take_regress_work};
use crate::realm::Realm;

/// Runs a script and returns its result with the number of text positions regress tried and the
/// number of patterns it compiled.
fn work(source: &str) -> (String, usize, usize) {
    let mut realm = Realm::new().expect("realm");
    let source = format!("String({source})");
    take_regress_work();
    let value = eval(&mut realm, &source);
    let (positions, compiled) = take_regress_work();
    (text(&realm.vm, value), positions, compiled)
}

fn tried(source: &str, result: &str) -> usize {
    let (actual, positions, _) = work(source);
    assert_eq!(actual, result, "{source}");
    positions
}

#[test]
fn split_tries_each_position_once() {
    // Near the end of the text every remaining position is tried, because the second program is
    // not worth it there. That part does not grow with the text.
    let tail: usize = (1..WORTH_COMPILING).map(|left| left + 1).sum();
    for length in [1000, 4000] {
        let expected = length + 1 - WORTH_COMPILING + tail;
        let source = format!("'a'.repeat({length}).split(/,/).length");
        assert_eq!(tried(&source, "1"), expected);
        let source = format!("'\\u03c0'.repeat({length}).split(/,/u).length");
        assert_eq!(tried(&source, "1"), expected);
        for separator in ["(b)\\1", "(?<q>b)\\k<q>", "(['\"]).*?\\1"] {
            let source = format!("'a'.repeat({length}).split(/{separator}/).length");
            assert_eq!(tried(&source, "1"), expected, "{separator}");
        }
        // An octal escape keeps the program that reads on after every failure.
        let source = format!("'a'.repeat({length}).split(/(b)\\2/).length");
        let quadratic = (1..=length).map(|left| left + 1).sum::<usize>();
        assert_eq!(tried(&source, "1"), quadratic);
    }
}

#[test]
fn a_sticky_match_does_not_read_ahead() {
    assert_eq!(tried("/b/y.test('a'.repeat(5000))", "false"), 1);
    assert_eq!(tried("/b/y.test('a'.repeat(5000)+'b')", "false"), 1);
    assert_eq!(tried("'a'.repeat(5000).search(/b/y)", "-1"), 1);
    assert_eq!(
        tried("'a'.repeat(5000).replace(/b/gy,'').length", "5000"),
        1
    );
    let tokens = "(function(){var s='ab  '.repeat(1000),r=/\\w+|\\s\\s/y,n=0;\
        while(r.lastIndex<3900&&r.test(s))n++;return n+' '+r.lastIndex})()";
    assert_eq!(tried(tokens, "1950 3900"), 1950);
}

/// At any later position this takes exponential time, in V8 as well. It must fail at the first.
#[test]
fn a_sticky_pattern_with_a_named_reference_does_not_read_ahead() {
    let source = "/(?!\\B(?:.{1,2}[^]?)+?(b{1,2}[a-f])+?)(?<n>[\\]]$|\\k<n>1{2})/y\
        .exec('1\\xff,'+'~'.repeat(70))";
    assert_eq!(tried(source, "null"), 1);
}

#[test]
fn an_anchored_pattern_is_tried_at_the_start_only() {
    let on =
        |pattern: &str, result: &str| tried(&format!("{pattern}.test('a'.repeat(5000))"), result);
    for pattern in [
        "/^zz/",
        "/^zz|^b/",
        "/^(?:z|b)[|]/",
        "/^[^a]/i",
        "/^\\|/v",
        "/^[[z]\\|]/v",
    ] {
        assert_eq!(on(pattern, "false"), 1, "{pattern}");
    }
    assert_eq!(on("/^a/", "true"), 1);
    // A reference to a group of the pattern means the same with one more group behind it.
    for pattern in [
        "/^(z)\\1/",
        "/^(a)(b)?\\2z/",
        "/^(?<n>z)\\k<n>/",
        "/^(?:(?<n>z)|(?<m>b))\\k<n>/",
        "/^\\k<n>(?<n>z)/",
        "/^\\kz/",
    ] {
        assert_eq!(on(pattern, "false"), 1, "{pattern}");
    }
    // The first four can match later in a text. In the others a number without a group is an
    // octal escape or a plain digit, which one more group could turn into a reference.
    for pattern in [
        "/^zz|b/",
        "/b|^zz/",
        "/^zz/m",
        "/(?:^z|b)/",
        "/^\\1/",
        "/^(z)\\2/",
        "/^(z)(?:b)(?=b)(?<!b)\\2/",
        "/^(z)[(]\\2/",
        "/^(z)\\(\\2/",
        "/^(z)\\12/",
        "/^z\\8/",
    ] {
        assert_eq!(on(pattern, "false"), 5001, "{pattern}");
    }
    let resumed =
        "(function(){var r=/^a/g;r.lastIndex=3;return r.test('a'.repeat(5000))+' '+r.lastIndex})()";
    assert_eq!(tried(resumed, "false 0"), 0);
    assert_eq!(
        tried("'a'.repeat(5000).replace(/^a/g,'').length", "4999"),
        1
    );
}

#[test]
fn the_second_program_is_only_compiled_when_it_is_used() {
    // Compiled patterns stay cached on the thread, so every line needs a pattern of its own.
    // Only the last one runs its pattern more than once.
    let compiled = |source: &str| work(source).2;
    let (short, long) = (WORTH_COMPILING - 1, WORTH_COMPILING);
    assert_eq!(compiled(&format!("/^b/.test('a'.repeat({short}))")), 1);
    assert_eq!(compiled(&format!("/^c/.test('a'.repeat({long}))")), 2);
    assert_eq!(compiled("/d/.test('a'.repeat(5000))"), 1);
    assert_eq!(compiled("/^(e)\\2/.test('a'.repeat(5000))"), 1);
    let repeated = "(function(){var s='a'.repeat(5000);for(var i=0;i<9;i++)/^f/.test(s)})()";
    assert_eq!(compiled(repeated), 2);
}

/// `P` stands for a text long enough to use the second program. The expected values are the ones
/// V8 gives.
#[test]
fn the_added_group_is_never_visible() {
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
