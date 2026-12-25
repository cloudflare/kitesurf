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

#[test]
fn plain_template_replace_global_match_and_scratch_reuse() {
    let source = r#"
    (() => {
      const out = [];
      const rg = /([a-z])(\d+)/g;
      rg.lastIndex = 5;
      out.push("gRep:" + "a1 b22 c333".replace(rg, "]") + ":" + rg.lastIndex + ":" +
        [RegExp.lastMatch, RegExp.$1, RegExp.$2, RegExp.lastParen,
         RegExp.leftContext, RegExp.rightContext].join(","));
      const rgMiss = /([a-z])(\d+)/g;
      rgMiss.lastIndex = 4;
      out.push("gMiss:" + "123".replace(rgMiss, "]") + ":" + rgMiss.lastIndex + ":" +
        RegExp.lastMatch);
      out.push("gDol:" + "a1 b22".replace(/([a-z])(\d+)/g, "$2:$1") + ":" +
        RegExp.$1 + ":" + RegExp.$2);
      const r1 = /([a-z])(\d+)/;
      r1.lastIndex = 4;
      out.push("nRep:" + "a1 b22".replace(r1, "X") + ":" + r1.lastIndex + ":" +
        [RegExp.lastMatch, RegExp.$1, RegExp.$2, RegExp.lastParen].join(","));
      const ry = /([a-z])(\d+)/y;
      ry.lastIndex = 3;
      out.push("yHit:" + "a1 b22".replace(ry, "X") + ":" + ry.lastIndex + ":" +
        [RegExp.lastMatch, RegExp.$1, RegExp.$2].join(","));
      ry.lastIndex = 1;
      out.push("yMiss:" + "a1 b22".replace(ry, "X") + ":" + ry.lastIndex + ":" +
        RegExp.lastMatch);
      const rm = /([a-z])(\d+)/g;
      rm.lastIndex = 9;
      out.push("gMatch:" + "x1 y22".match(rm).join("|") + ":" + rm.lastIndex + ":" +
        [RegExp.lastMatch, RegExp.$1, RegExp.$2].join(","));
      const cleaned = "caf\u00e9".replace(/\u00e9/g, "e");
      out.push("lat:" + cleaned + ":" + /^cafe$/.test(cleaned) + ":" +
        "caf\u00e9".replace(/\u00e9/, "e"));
      const longCleaned = ("x".repeat(20) + "\u00e9" + "y".repeat(20)).replace(/\u00e9/g, "Z");
      out.push("longLat:" + longCleaned.length + ":" + /^x+Zy+$/.test(longCleaned));
      const wideSame = (re, text) => {
        re.lastIndex = 0;
        const ascii = re.exec(text);
        re.lastIndex = 0;
        const wide = re.exec('\u20ac' + text);
        const av = ascii ? ascii[0] : 'null';
        const wv = wide ? wide[0] : 'null';
        return av === wv ? av : 'DIFF:' + av + '/' + wv;
      };
      const scratchOut = [
        /(a)(b)/.exec("ab")[2],
        /^[a-z]+\d$/.test("hello5"),
        RegExp.$1,
        /(?<=x)[a-z]+/.exec("xabc")[0],
        /a{2,3}b/u.exec("aaab").index,
        /\D*[\W]??/u.exec(">")[0],
        /TNQP=([^;]*)/ui.exec("xxTNQP=v;yy")[1],
        wideSame(/xa+?y/u, 'xaaay'),
        wideSame(/xa{2,3}y/u, 'xaaay'),
        wideSame(/a+b/u, 'aaab'),
        wideSame(/(?<=x[a-z]+)y/u, 'xabcy'),
        /(?:ab){300}/.exec("ab".repeat(300))[0].length,
      ];
      out.push("scratch:" + scratchOut.join(","));
      return out.join(" ; ");
    })()
    "#;
    let expected = concat!(
        "gRep:] ] ]:0:c333,c,333,333,a1 b22 , ; gMiss:123:0:c333 ; ",
        "gDol:1:a 22:b:b:22 ; nRep:X b22:4:a1,a,1,1 ; yHit:a1 X:6:b22,b,22 ; ",
        "yMiss:a1 b22:0:b22 ; gMatch:x1|y22:0:y22,y,22 ; lat:cafe:true:cafe ; ",
        "longLat:41:true ; scratch:b,true,,abc,0,>,v,xaaay,xaaay,aaab,y,600"
    );
    check(source, expected);
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1 << 60);
    let actual = engine.eval_script(source).expect("fueled");
    assert_eq!(actual, expected);
}

#[test]
fn plain_template_replace_charges_and_exhausts_fuel() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(50_000);
    let replaced = engine
        .eval_script("'a'.repeat(200).replace(/(a)/g, 'x').length")
        .expect("replace");
    assert_eq!(replaced, "200");
    assert!(engine.realm().vm.fuel < 50_000);
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    engine
        .eval_script("var s = 'a'.repeat(80) + '!'; var slow = /(a|a)*$/g; slow.lastIndex = 7;")
        .expect("setup");
    engine.realm_mut().vm.reset_fuel(2_000);
    let error = engine
        .eval_script("s.replace(slow, 'x')")
        .expect_err("fuel");
    assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    let statics = engine
        .eval_script("slow.lastIndex + ':' + RegExp.lastMatch + ':' + RegExp.$1")
        .expect("statics");
    assert_eq!(statics, "0:a:a");
}
