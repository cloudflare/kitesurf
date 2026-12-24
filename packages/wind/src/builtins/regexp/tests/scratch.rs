// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::Engine;
use crate::vm::FUEL_EXHAUSTED_MESSAGE;

fn check(src: &str, expected: &str) {
    assert_eq!(crate::eval_fresh(src).expect(src), expected);
}

#[test]
fn nested_matches_reenter_same_pattern() {
    check(
        r#"
        var r = /([a-z])(\d+)/g;
        var log = [];
        var out = 'a1 b22'.replace(r, function(match, c, d) {
            var m = /([a-z])(\d+)/g.exec(c + '9');
            log.push(m[0] + ':' + m[1] + ':' + m[2]);
            return c.toUpperCase() + d;
        });
        var m = r.exec('z3');
        [out, log.join(','), m[0], m[1], m[2], r.lastIndex].join('|')
        "#,
        "A1 B22|a9:a:9,b9:b:9|z3|z|3|2",
    );
    check(
        r#"
        var r = /([a-z])(\d+)/;
        var inner;
        var out = 'a1'.replace(r, function(m, c, d) {
            inner = r.exec('x9');
            return m + '-' + inner[0];
        });
        [out, inner[0]].join('|')
        "#,
        "a1-x9|x9",
    );
    check(
        r#"
        var r = /([a-z])(\d+)/y;
        var inner;
        r.lastIndex = { valueOf: function() {
            r.lastIndex = 0;
            inner = r.exec('q7');
            return 2;
        } };
        var m = r.exec('--b42');
        [inner[0], inner[1], inner[2], m[0], m[1], m[2], m.index, r.lastIndex].join('|')
        "#,
        "q7|q|7|b42|b|42|2|5",
    );
    check(
        r#"
        var r = /([a-z])(\d+)/g;
        var inner;
        r.lastIndex = 3;
        Object.defineProperty(r, 'exec', { get: function() {
            r.lastIndex = 0;
            inner = RegExp.prototype.exec.call(r, 'm8');
            r.lastIndex = 3;
            return RegExp.prototype.exec;
        } });
        var ok = r.test('---k5');
        [ok, inner[0], inner[1], inner[2], r.lastIndex, RegExp.$1, RegExp.$2].join('|')
        "#,
        "true|m8|m|8|5|k|5",
    );
}

#[test]
fn many_groups_and_nested_loops_stay_bounded_and_exact() {
    check(
        r#"
        var m = new RegExp('(a)'.repeat(150)).exec('a'.repeat(150));
        var lm = new RegExp('(?:a|b)+c'.repeat(70)).exec('abc'.repeat(70));
        var dm = /(?:a|ab){200}z/.exec('a'.repeat(200) + 'z');
        var nm = /((a+){2}){2}b/.exec('aaaab');
        var normal = /([x-z]+)(\d+)/.exec('yy42');
        [m.length, m[1], m[150], lm[0].length === 210, dm[0].length === 201,
         nm[0], nm[1], nm[2], normal[0], normal[1], normal[2]].join('|')
        "#,
        "151|a|a|true|true|aaaab|aa|a|yy42|yy|42",
    );
}

#[test]
fn backtracking_after_failed_attempt_and_lookbehind() {
    check(
        r#"
        var m = /((?:a|b)+)(x)?d/.exec('abx_ad');
        var lb = /(?<=(a)(b))c/.exec('xxabc');
        var nlb = /(?<!(x))y/.exec('xy ay');
        var nested = /(?<=(?=(a))(a))b/.exec('ab');
        var la = /(?:(?=(a))ab|ac)/.exec('ac');
        [m[0], m[1], m[2] === undefined, m.index,
         lb[0], lb[1], lb[2], lb.index,
         nlb[0], nlb[1] === undefined, nlb.index,
         nested[0], nested[1], nested[2], nested.index,
         la[0], la[1] === undefined].join('|')
        "#,
        "ad|a|true|4|c|a|b|4|y|true|4|b|a|a|1|ac|true",
    );
}

#[test]
fn named_groups_indices_search_split_and_subclassed_statics() {
    check(
        r#"
        var n = /(?<k>\w+)=(?<v>\d+)/.exec('x=42');
        var dup = /(?:(?<x>a)|(?<x>b))\k<x>/.exec('bb');
        var d = /(a)(b)?/d.exec('za');
        var dn = /(?<h>[a-z])(\d+)?/d.exec('p9');
        var sr = 'xxa7yy'.search(/([a-z])(\d)/);
        var sm = RegExp.lastMatch, s1 = RegExp.$1, s2 = RegExp.$2;
        var tr = /([a-z])(\d)/.test('zzb9');
        var tm = RegExp.lastMatch, t1 = RegExp.$1, t2 = RegExp.$2;
        var sp1 = 'a1b22c'.split(/(\d+)/).join(',');
        var sp2 = 'ab'.split(/(x)?/).map(String).join(',');
        [n[0], n[1], n[2], n.groups.k, n.groups.v, dup[0],
         d.indices[0].join(','), d.indices[1].join(','),
         d.indices[2] === undefined, d.indices.groups === undefined,
         dn.indices[0].join(','), dn.indices[2].join(','), dn.indices.groups.h.join(','),
         sr, sm, s1, s2, tr, tm, t1, t2, sp1, sp2].join('|')
        "#,
        concat!(
            "x=42|x|42|x|42|bb|1,2|1,2|true|true|0,2|1,2|0,1|2|a7|a|7|true|b9|b|9|",
            "a,1,b,22,c|a,undefined,b"
        ),
    );
}

#[test]
fn fuel_exhaustion_mid_match_leaves_pattern_reusable() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var r = /^(?:(a)|(aa))+(?=(x)?b)b/; var bad = 'a'.repeat(40) + '!';")
        .expect("setup");
    engine.realm_mut().vm.reset_fuel(50_000);
    let error = engine.eval_script("r.exec(bad)").expect_err("fuel");
    assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
    engine.realm_mut().vm.reset_fuel(100_000);
    let matched = engine
        .eval_script(
            "var m = r.exec('aab'); [m[0], m[1], m[2] === undefined, m[3] === undefined].join('|')",
        )
        .expect("reuse");
    assert_eq!(matched, "aab|a|true|true");
    engine.realm_mut().vm.reset_fuel(100_000);
    let other = engine
        .eval_script(concat!(
            "var m2 = /^(?:(a)|(aa))+d$/.exec('aaad'); ",
            "[m2[0], m2[1], m2[2] === undefined].join('|')"
        ))
        .expect("fresh");
    assert_eq!(other, "aaad|a|true");
}
