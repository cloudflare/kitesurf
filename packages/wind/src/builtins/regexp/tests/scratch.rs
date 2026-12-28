// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DefaultHost;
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

#[test]
fn non_ascii_alt_min_len_and_unipoker_patterns() {
    let source = concat!(
        r#"
        (() => {
          const out = [];
          const flushRe =
            /([\u{1f0a1}-\u{1f0ae}]{5})|([\u{1f0b1}-\u{1f0be}]{5})|"#,
        r#"([\u{1f0c1}-\u{1f0ce}]{5})|([\u{1f0d1}-\u{1f0de}]{5})/u;
          const straightRe =
            /([\u{1f0a1}\u{1f0b1}\u{1f0d1}\u{1f0c1}]"#,
        r#"[\u{1f0ae}\u{1f0be}\u{1f0de}\u{1f0ce}]"#,
        r#"[\u{1f0ad}\u{1f0bd}\u{1f0dd}\u{1f0cd}]"#,
        r#"[\u{1f0ab}\u{1f0bb}\u{1f0db}\u{1f0cb}]"#,
        r#"[\u{1f0aa}\u{1f0ba}\u{1f0da}\u{1f0ca}])|"#,
        r#"[\u{1f0ae}\u{1f0be}\u{1f0de}\u{1f0ce}]"#,
        r#"[\u{1f0ad}\u{1f0bd}\u{1f0dd}\u{1f0cd}]"#,
        r#"[\u{1f0ab}\u{1f0bb}\u{1f0db}\u{1f0cb}]"#,
        r#"[\u{1f0aa}\u{1f0ba}\u{1f0da}\u{1f0ca}]"#,
        r#"[\u{1f0a9}\u{1f0b9}\u{1f0d9}\u{1f0c9}]/u;
          const kindRe =
            /(?:[\u{1f0a1}\u{1f0b1}\u{1f0d1}\u{1f0c1}]{2,4})|"#,
        r#"(?:[\u{1f0ae}\u{1f0be}\u{1f0de}\u{1f0ce}]{2,4})|"#,
        r#"(?:[\u{1f0a2}\u{1f0b2}\u{1f0d2}\u{1f0c2}]{2,4})/u;
          const royal = "\u{1f0a1}\u{1f0ae}\u{1f0ad}\u{1f0ab}\u{1f0aa}";
          const pair = "\u{1f0a1}\u{1f0be}\u{1f0ad}\u{1f0a2}\u{1f0c2}";
          const miss = "\u{1f0a1}\u{1f0be}\u{1f0cd}\u{1f0db}\u{1f0a3}";
          out.push("rf:" + Boolean(royal.match(flushRe)[1]) + ":" +
            Boolean(royal.match(straightRe)[1]) + ":" + royal.match(kindRe));
          out.push("pair:" + pair.match(flushRe) + ":" + pair.match(straightRe) +
            ":" + pair.match(kindRe)[0].length + ":" + pair.match(kindRe).index);
          out.push("miss:" + miss.match(flushRe) + ":" + miss.match(straightRe) +
            ":" + miss.match(kindRe) + ":" + "\u{1f0a1}".match(kindRe));
          out.push("mod64:" + "\u0140\u0100".match(/[\u0100]|[\u0140]/u).index +
            ":" + "\u0140\u0100".match(/[\u0100]+/u).index +
            ":" + "\u0140\u0100".match(/[\u0100]+/u)[0].charCodeAt(0));
          out.push("inv:" + "\u0100\u0106\u0140\u0101".match(/[^\u0100-\u0105]+/u)[0].length +
            ":" + "\u0150\u01ff".match(/[\u0100-\u0200]{2}/u)[0].length);
          const sy = /([a-z])(\d)/y;
          sy.lastIndex = 2;
          const sm1 = "xxa5yy".match(sy);
          const sm2 = "xxa5yy".match(sy);
          sy.lastIndex = 99;
          const sm3 = "xxa5yy".match(sy);
          out.push("sy:" + sm1[0] + "," + sm1[1] + "," + sm1[2] + "," + sm2 +
            "," + sm3 + "," + sy.lastIndex);
          const nm = "p9".match(/(?<h>[a-z])(\d)/d);
          out.push("nm:" + nm.groups.h + "," + nm.indices[1].join("-"));
          /(a)(b)/.test("xyabz");
          out.push("cap:" + [RegExp.lastMatch, RegExp.$1, RegExp.$2,
            RegExp.lastParen].join(","));
          /z/.test("wzx");
          out.push("clr:" + [RegExp.lastMatch, RegExp.$1, RegExp.$2,
            RegExp.lastParen, RegExp.leftContext, RegExp.rightContext,
            RegExp.input].join(","));
          RegExp.input = "override";
          out.push("ovr:" + [RegExp.input, RegExp.lastMatch, RegExp.leftContext,
            RegExp.rightContext].join(","));
          /q/.test("pq!");
          out.push("aft:" + [RegExp.input, RegExp.lastMatch, RegExp.leftContext,
            RegExp.rightContext].join(","));
          return out.join(" | ");
        })()
        "#
    );
    let expected = concat!(
        "rf:true:true:null | pair:null:null:4:6 | miss:null:null:null:null | ",
        "mod64:0:1:256 | inv:2:2 | sy:a5,a,5,null,null,0 | nm:p,0-1 | ",
        "cap:ab,a,b,b | clr:z,,,,w,x,wzx | ovr:override,z,w,x | aft:pq!,q,p,!"
    );
    check(source, expected);
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1 << 60);
    let actual = engine.eval_script(source).expect("fueled");
    assert_eq!(actual, expected);
}

#[test]
fn buffered_legacy_statics_survive_gc() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("/x/.test('pre_' + String(42) + '_x_post')")
            .expect("young subject"),
        "true"
    );
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
    assert_eq!(
        engine
            .eval_script(concat!(
                "(() => { const a = []; for (let i = 0; i < 200; i++) ",
                "a.push('churn_' + i); return a.length; })()"
            ))
            .expect("churn"),
        "200"
    );
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
    assert_eq!(
        engine
            .eval_script(concat!(
                "[RegExp.input, RegExp.lastMatch, RegExp.leftContext, ",
                "RegExp.rightContext, RegExp.$1].join('|')"
            ))
            .expect("buffered statics"),
        "pre_42_x_post|x|pre_42_|_post|"
    );
    assert_eq!(
        engine
            .eval_script("/y/.test('a' + 'y' + 'b'); RegExp.input = 'custom'; 0")
            .expect("set input"),
        "0"
    );
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
    assert_eq!(
        engine
            .eval_script(concat!(
                "[RegExp.input, RegExp.lastMatch, RegExp.leftContext, ",
                "RegExp.rightContext].join('|')"
            ))
            .expect("flushed input"),
        "custom|y|a|b"
    );
}

#[test]
fn legacy_statics_across_operations_and_fast_paths() {
    let source = r#"(() => {
  const snap = () => [
    RegExp.lastMatch, RegExp.lastParen, RegExp.leftContext, RegExp.rightContext,
    RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4, RegExp.$5,
    RegExp.$6, RegExp.$7, RegExp.$8, RegExp.$9,
  ].join(",");
  const out = [];
  "xacdefghijy".replace(/(a)(b)?(c)(d)(e)(f)(g)(h)(i)(j)/g, "$1$3");
  out.push("d10opt:" + snap());
  "xabcdefghijy".replace(/(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)/g, "$9-$1");
  out.push("d10full:" + snap());
  "1234567".replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  out.push("thou:" + snap());
  "  value  ".replace(/^\s+|\s+$/g, "");
  out.push("trim:" + snap());
  "xabcdefghijy".replace(/(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)/g, "$1");
  "zzz".replace(/^\s+|\s+$/g, "");
  out.push("trimMiss:" + snap());
  "a-b-c".replace(/-/g, "+");
  out.push("litShortG:" + snap());
  "a-b-c".replace(/-/, "+");
  out.push("litShort1:" + snap());
  "0123456789abcdef--tail".replace(/--/g, ":");
  out.push("litGen:" + snap());
  "x(1)".replace(/(\d)/, "X");
  "abcdef".replace(/-/g, "+");
  "0123456789abcdef".replace(/--/g, ":");
  out.push("litMiss:" + snap());
  "pre1234567890post".split(/(1)(2)(3)(4)(5)(6)(7)(8)(9)(0)/);
  out.push("split10:" + snap());
  "p:q:r".split(/:/);
  out.push("split0:" + snap());
  const rWord = /\w+/;
  rWord.test("a");
  /(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)/.test("preabcdefghijpost");
  out.push("test10:" + snap());
  rWord.test("  hi  ");
  out.push("testFast:" + snap());
  rWord.test("   ");
  out.push("testFastMiss:" + snap());
  /(a)(b)?(c)(d)(e)(f)(g)(h)(i)(j)/.exec("L_acdefghij_R");
  out.push("exec10:" + snap());
  /hi/.exec("..hi!!");
  out.push("exec0:" + snap());
  Array.from("p1a2b q3c4d".matchAll(/(\d)([a-z])(\d)([a-z])/g));
  out.push("matchAllCap:" + snap());
  Array.from("  a  b  ".matchAll(/[a-z]+/g));
  out.push("matchAll0:" + snap());
  return out.join("\n");
})()"#;
    let expected = concat!(
        "d10opt:acdefghij,j,x,y,a,,c,d,e,f,g,h,i\n",
        "d10full:abcdefghij,j,x,y,a,b,c,d,e,f,g,h,i\n",
        "thou:,567,1234,567,567,,,,,,,,\n",
        "trim:  ,,  value,,,,,,,,,,\n",
        "trimMiss:abcdefghij,j,x,y,a,b,c,d,e,f,g,h,i\n",
        "litShortG:-,,a-b,c,,,,,,,,,\n",
        "litShort1:-,,a,b-c,,,,,,,,,\n",
        "litGen:--,,0123456789abcdef,tail,,,,,,,,,\n",
        "litMiss:1,1,x(,),1,,,,,,,,\n",
        "split10:1234567890,0,pre,post,1,2,3,4,5,6,7,8,9\n",
        "split0::,,p:q,r,,,,,,,,,\n",
        "test10:abcdefghij,j,pre,post,a,b,c,d,e,f,g,h,i\n",
        "testFast:hi,,  ,  ,,,,,,,,,\n",
        "testFastMiss:hi,,  ,  ,,,,,,,,,\n",
        "exec10:acdefghij,j,L_,_R,a,,c,d,e,f,g,h,i\n",
        "exec0:hi,,..,!!,,,,,,,,,\n",
        "matchAllCap:3c4d,d,p1a2b q,,3,c,4,d,,,,,\n",
        "matchAll0:b,,  a  ,  ,,,,,,,,,"
    );
    check(source, expected);
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1 << 60);
    assert_eq!(engine.eval_script(source).expect("fueled"), expected);
}

#[test]
fn legacy_statics_nested_callbacks_exceptions_and_fuel() {
    let source = r#"(() => {
  const snap = () => [
    RegExp.lastMatch, RegExp.lastParen, RegExp.leftContext, RegExp.rightContext,
    RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4, RegExp.$5,
    RegExp.$6, RegExp.$7, RegExp.$8, RegExp.$9,
  ].join(",");
  const out = [];
  const cbLog = [];
  "a1 b2".replace(/([a-z])(\d)/g, (m, a, b) => {
    cbLog.push("before:" + snap());
    /(Z)(9)/.exec("pZ9q");
    cbLog.push("after:" + snap());
    return b + a;
  });
  out.push("nestedG:" + cbLog.join(" | ") + " || final:" + snap());
  const cb1 = [];
  "a1 b2".replace(/([a-z])(\d)/, (m, a, b) => {
    cb1.push("before:" + snap());
    /(Q)/.test("xQy");
    cb1.push("after:" + snap());
    return "X";
  });
  out.push("nested1:" + cb1.join(" | ") + " || final:" + snap());
  /(S)(E)/.exec("0SE1");
  try {
    "a1 b2".replace(/([a-z])(\d)/g, () => { throw new Error("cb"); });
  } catch (_) {}
  out.push("errCb:" + snap());
  try {
    "a1 b2".replace(/([a-z])(\d)/g, () => {
      /(N)/.exec("kNm");
      throw new Error("nested");
    });
  } catch (_) {}
  out.push("errNested:" + snap());
  /(K)(L)/.exec("uKLv");
  try {
    "ab".replace(/(a)/, { toString() { throw new Error("tpl"); } });
  } catch (_) {}
  out.push("errTpl:" + snap());
  /(K)(L)/.exec("uKLv");
  try {
    const r = /(a)/g;
    r.lastIndex = Symbol();
    r.exec("a");
  } catch (_) {}
  out.push("errLi:" + snap());
  return out.join("\n");
})()"#;
    let expected = concat!(
        "nestedG:before:b2,2,a1 ,,b,2,,,,,,, | after:Z9,9,p,q,Z,9,,,,,,,",
        " | before:Z9,9,p,q,Z,9,,,,,,, | after:Z9,9,p,q,Z,9,,,,,,,",
        " || final:Z9,9,p,q,Z,9,,,,,,,\n",
        "nested1:before:a1,1,, b2,a,1,,,,,,, | after:Q,Q,x,y,Q,,,,,,,,",
        " || final:Q,Q,x,y,Q,,,,,,,,\n",
        "errCb:b2,2,a1 ,,b,2,,,,,,,\n",
        "errNested:N,N,k,m,N,,,,,,,,\n",
        "errTpl:KL,L,u,v,K,L,,,,,,,\n",
        "errLi:KL,L,u,v,K,L,,,,,,,"
    );
    check(source, expected);
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1 << 60);
    assert_eq!(engine.eval_script(source).expect("fueled"), expected);
    engine
        .eval_script(concat!(
            "var big = 'a'.repeat(80000); var rw = /\\w+/; rw.test('x');",
            "/(P)(Q)/.exec('1PQ2');"
        ))
        .expect("warmup");
    engine.realm_mut().vm.reset_fuel(1_000);
    let error = engine.eval_script("rw.test(big)").expect_err("exhaust");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert_eq!(
        engine
            .eval_script(concat!(
                "[RegExp.lastMatch,RegExp.$1,RegExp.$2,",
                "RegExp.leftContext,RegExp.rightContext].join(',')"
            ))
            .expect("after exhaust"),
        "PQ,P,Q,1,2"
    );
}
