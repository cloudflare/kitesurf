// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use crate::counters::{Event, total};
use crate::{Engine, eval_fresh};

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn leaf_math_and_char_code_at_match_v8_across_call_forms() {
    let source = r#"(() => {
      const show = (v) => Object.is(v, -0) ? "-0" : String(v);
      const sq = Math.sqrt;
      const shortStr = "hello";
      const longStr = "abcdefghijklmnopqrstuvwxyz";
      const latin = "\u00e9";
      const wide = "\u20ac";
      const asciiSlice = "0123456789abcdef".slice(0, 8);
      const utfSlice = "a\u20acb\u20acc".slice(1, 4);
      const concat = (a, b) => a + b;
      const rope = concat("abcdefghijklmnopqrstuvwx".slice(0, 24), "x");
      let buf = "";
      for (let i = 0; i < 40; i++) buf += "ab";
      const bufSlice = buf.slice(2, 20);
      const cc = String.prototype.charCodeAt;
      const out = [
        Math.floor(1.9),
        Math.ceil(-0.5),
        Math.floor(),
        Math.max(-1, -2),
        Math.trunc(-1.9),
        Math.round(-0.5),
        Math.abs(-2147483648),
        Math.abs(-0),
        Math.sqrt(),
        Math.imul(3, 1),
        Math.min(-0, 0),
        Math.round(),
        Math.min(3, 4, 5),
        sq(16),
        Math.sqrt.call(null, 25),
        Math.sqrt.apply(null, [36]),
        Math.sqrt(-0),
        Math.floor("0"),
        Math.floor("1.9"),
        Math.ceil("0.1"),
        Math.trunc("12.9"),
        Math.round("12.1"),
        Math.abs("-120"),
        Math.floor("120.9"),
        shortStr.charCodeAt(-1),
        shortStr.charCodeAt(1),
        shortStr.charCodeAt(99),
        utfSlice.charCodeAt(9),
        asciiSlice.charCodeAt(0),
        latin.charCodeAt(0),
        wide.charCodeAt(0),
        longStr.charCodeAt(5),
        utfSlice.charCodeAt(0),
        "x".charCodeAt(0),
        cc.call(shortStr, 0),
        cc.call(rope, 24),
        buf.charCodeAt(5),
        bufSlice.charCodeAt(3),
        buf.charCodeAt(99),
        bufSlice.charCodeAt(18),
      ];
      return out.map(show).join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "1|-0|NaN|-1|-1|-0|2147483648|0|NaN|3|-0|NaN|3|4|5|6|-0|0|1|1|12|12|\
         120|120|NaN|101|NaN|NaN|48|233|8364|102|8364|120|104|120|98|98|NaN|NaN"
    );
}

#[test]
fn hot_collections_has_own_forward_and_assign_edge_cases() {
    let source = r#"(() => {
      const m = new Map();
      m.set();
      const mapGroup = [m.get(), m.has(), m.get("missing")];
      m.set("k", 42);
      mapGroup.push(m.get("k"));
      mapGroup.push(m.has("k"));
      m.set("x", 1, 2);
      mapGroup.push(m.size);
      let mapErr = "";
      try { Map.prototype.get.call({}, "k2"); } catch (e) { mapErr = e.name; }

      const s = new Set();
      s.add();
      const setGroup = [s.has()];
      s.add("x");
      setGroup.push(s.has("x"));
      setGroup.push(s.size);

      const wm = new WeakMap();
      const k1 = {}, k2 = {}, k3 = {}, sym = Symbol("s");
      wm.set(k1, 20);
      wm.set(k2, 10);
      const weakGroup = [
        wm.get(k1), wm.get(k2), wm.has(k1), wm.has(k3), wm.get(sym)
      ];

      const o = { a: 1 };
      const h = Object.prototype.hasOwnProperty;
      const px = new Proxy({ a: 1 }, {});
      const hasGroup = [
        o.hasOwnProperty("a"),
        o.hasOwnProperty("a", "x"),
        o.hasOwnProperty(),
        h.call(o, "a"),
        h.call({ undefined: 1 }),
        h.call(px, "a"),
        Object.hasOwn(o, "a"),
        Object.hasOwn({ undefined: 1 }),
      ];
      let callErr = "";
      try { h.call(); } catch (e) { callErr = e.name; }
      hasGroup.push(callErr);

      const a2 = Object.assign({}, { a: 2 });
      const a3 = Object.assign({}, { a: 2 }, { b: 5 });

      const arr = [10, 20, 30];
      const arr2 = [10, 20];
      const extra = [1];
      extra.push(2);
      extra.push(3);
      extra.indexOf(2);
      extra.includes(2);
      arr.indexOf(30);
      arr.includes(30);
      const arrGroup = [
        arr.push(40, 50),
        arr2.push(),
        arr.indexOf(99, 0),
        arr.includes(99, 0),
      ];

      return [
        mapGroup.join(","),
        mapErr,
        setGroup.join(","),
        weakGroup.join(","),
        hasGroup.join(","),
        a2.a,
        a3.b,
        arrGroup.join(","),
        Date.now() >= 0,
      ].join("|");
    })()"#;
    assert_eq!(
        eval(source),
        ",true,,42,true,3|TypeError|true,true,2|20,10,true,false,|\
         true,true,false,true,true,true,true,true,TypeError|2|5|5,2,-1,false|true"
    );
}

#[test]
fn monkey_patching_bypasses_leaf_and_hot_shortcuts() {
    let source = r#"(() => {
      const m = new Map([["k", 1]]);
      const o = { a: 1 };
      function target() { return 1; }
      for (let i = 0; i < 100; i++) {
        Math.sqrt(9);
        "abc".charCodeAt(1);
        m.get("k");
        o.hasOwnProperty("a");
        target.call(null);
      }

      const origSqrt = Math.sqrt;
      const origCC = String.prototype.charCodeAt;
      Math.sqrt = () => 400;
      String.prototype.charCodeAt = () => 44;
      const r1 = Math.sqrt(9) + "x".charCodeAt(0);
      Math.sqrt = origSqrt;
      String.prototype.charCodeAt = origCC;

      const origGet = Map.prototype.get;
      const origHas = Object.prototype.hasOwnProperty;
      Map.prototype.get = () => 2600;
      Object.prototype.hasOwnProperty = () => 64;
      const r2 = m.get("k") + o.hasOwnProperty("a");
      Map.prototype.get = origGet;
      Object.prototype.hasOwnProperty = origHas;

      const origCall = Function.prototype.call;
      Function.prototype.call = function() { return 555; };
      const r3 = target.call(null);
      Function.prototype.call = origCall;

      return [r1, r2, r3].join("|");
    })()"#;
    assert_eq!(eval(source), "444|2664|555");
}

#[test]
fn leaf_and_hot_shortcuts_avoid_builtin_calls() {
    if cfg!(feature = "gc_zeal") {
        return;
    }
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            var m = new Map(), s = new Set(), wm = new WeakMap();
            var key = {}, missing = {};
            wm.set(key, 7);
            var o = { a: 1, b: 2 };
            var h = Object.prototype.hasOwnProperty;
            var src = { x: 3 };
            var arr = [10, 20, 30];
            var flat = "hello world";
            var dt = new Date(12345), ws = new WeakSet();
            var concat = (a, b) => a + b;
            var rope = concat("a text that is much too long to be copied ", "when it is joined");
            function spin(n) {
                var total = 0;
                for (var i = 0; i < n; i++) {
                    total += Math.floor(i + 1.5);
                    total += Math.ceil(i + 0.5);
                    total += Math.trunc(i + 1.9);
                    total += Math.round(i + 0.4);
                    total += Math.abs(-i);
                    total += Math.sqrt(i + 1);
                    total += Math.min(i, 2);
                    total += Math.max(i, 2);
                    total += Math.imul(i, 3);
                    total += flat.charCodeAt(i % flat.length);
                    total += rope.charCodeAt(i % rope.length);
                    m.set(i % 3, i);
                    total += m.get(i % 3);
                    total += m.has(i % 3) ? 1 : 0;
                    s.add(i % 4);
                    total += s.has(i % 4) ? 1 : 0;
                    total += wm.get(key);
                    total += wm.has(key) ? 1 : 0;
                    total += o.hasOwnProperty("a") ? 1 : 0;
                    total += h.call(o, "b") ? 1 : 0;
                    total += Object.hasOwn(o, "a") ? 1 : 0;
                    total += Object.assign({}, src).x;
                    total += arr.indexOf(20);
                    total += arr.includes(30) ? 1 : 0;
                    total += arr.push(i);
                    arr.pop();
                    total += Date.now() > 0 ? 1 : 0;
                    total += flat.charAt(i % flat.length).length;
                    total += flat.codePointAt(i % flat.length);
                    total += flat.at(-1).length;
                    total += String.fromCharCode(65 + (i & 15)).length;
                    total += dt.getTime() === 12345 ? 1 : 0;
                    total += dt.valueOf() === 12345 ? 1 : 0;
                    total += Number.isFinite(i) ? 1 : 0;
                    total += Number.isInteger(i) ? 1 : 0;
                    total += Number.isNaN(i) ? 0 : 1;
                    total += isFinite(1.5) ? 1 : 0;
                    total += isNaN(i) ? 0 : 1;
                    total += Array.isArray(arr) ? 1 : 0;
                    total += o.valueOf() === o ? 1 : 0;
                    ws.add(key);
                    total += ws.has(key) ? 1 : 0;
                }
                return total;
            }
            "#,
        )
        .expect("setup");
    engine.eval_script("spin(2)").expect("warm");
    let before = total(Event::BuiltinCall);
    let first = engine.eval_script("spin(10)").expect("spin");
    assert_eq!(total(Event::BuiltinCall) - before, 0);
    let second = engine.eval_script("spin(10)").expect("spin repeat");
    assert_ne!(first, "0");
    assert_eq!(first, second);
}

#[test]
fn leaf_string_char_at_code_point_at_and_at_match_v8() {
    let source = r#"(() => {
      const show = (v) => v === undefined ? "undef" : String(v);
      const shortStr = "hello";
      const asciiSlice = "0123456789abcdef".slice(2, 10);
      const utfSlice = "a\u20acb\u20acc".slice(1, 4);
      const concat = (a, b) => a + b;
      const rope = concat("abcdefghijklmnopqrstuvwx".slice(0, 24), "yz");
      const surrRope = concat("0123456789abcdefghij\uD83D", "\uDE00tail");
      let buf = "";
      for (let i = 0; i < 40; i++) buf += "ab";
      const bufSlice = buf.slice(2, 20);
      const emoji = "\uD83D\uDE00";
      const loneHi = "\uD800";
      const loneLo = "\uDC00";
      class SubStr extends String {}
      const sub = new SubStr("hi!");
      const boxed = new String("xyz");
      const shadowed = new String("abc");
      shadowed.charAt = () => "own";
      const ca = String.prototype.charAt;
      const cp = String.prototype.codePointAt;
      const sa = String.prototype.at;

      const charAtRes = [
        shortStr.charAt(),
        shortStr.charAt(undefined),
        shortStr.charAt(NaN),
        shortStr.charAt(-0),
        shortStr.charAt(-1),
        shortStr.charAt(1),
        shortStr.charAt(1.9),
        shortStr.charAt(99),
        shortStr.charAt(Infinity),
        shortStr.charAt(-Infinity),
        "\u00e9".charAt(0),
        "\u20ac".charAt(0),
        emoji.charAt(0).charCodeAt(0),
        emoji.charAt(1).charCodeAt(0),
        asciiSlice.charAt(0),
        utfSlice.charAt(0),
        rope.charAt(24),
        buf.charAt(5),
        bufSlice.charAt(3),
        boxed.charAt(1),
        sub.charAt(1),
        shadowed.charAt(0),
        ca.call(shortStr, 4),
        ca.call(rope, 25),
        ca.call("\u20ac", 0),
      ];

      const cpRes = [
        shortStr.codePointAt(),
        shortStr.codePointAt(undefined),
        shortStr.codePointAt(NaN),
        shortStr.codePointAt(-0),
        shortStr.codePointAt(-1),
        shortStr.codePointAt(1),
        shortStr.codePointAt(1.9),
        shortStr.codePointAt(99),
        "\u00e9".codePointAt(0),
        "\u20ac".codePointAt(0),
        emoji.codePointAt(0),
        emoji.codePointAt(1),
        loneHi.codePointAt(0),
        loneLo.codePointAt(0),
        asciiSlice.codePointAt(0),
        rope.codePointAt(24),
        surrRope.codePointAt(20),
        boxed.codePointAt(1),
        sub.codePointAt(2),
        cp.call(shortStr, 0),
        cp.call(emoji, 0),
      ];

      const atRes = [
        shortStr.at(),
        shortStr.at(undefined),
        shortStr.at(NaN),
        shortStr.at(-0),
        shortStr.at(-1),
        shortStr.at(-5),
        shortStr.at(-6),
        shortStr.at(1),
        shortStr.at(1.9),
        shortStr.at(-1.9),
        shortStr.at(5),
        "".at(-1),
        "\u00e9".at(0),
        emoji.at(0).charCodeAt(0),
        emoji.at(-1).charCodeAt(0),
        asciiSlice.at(-2),
        rope.at(-1),
        bufSlice.at(-1),
        boxed.at(-1),
        sub.at(-1),
        sa.call(shortStr, -2),
      ];

      const fccRes = [
        String.fromCharCode(65),
        String.fromCharCode(0).charCodeAt(0),
        String.fromCharCode(127).charCodeAt(0),
        String.fromCharCode(128).charCodeAt(0),
        String.fromCharCode(0x20ac),
        String.fromCharCode(65.9),
        String.fromCharCode(65, 66),
        String.fromCharCode.call(null, 67),
      ];

      return [
        charAtRes.map(show).join(","),
        cpRes.map(show).join(","),
        atRes.map(show).join(","),
        fccRes.map(show).join(","),
      ].join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "h,h,h,h,,e,e,,,,é,€,55357,56832,2,€,y,b,b,y,i,own,o,z,€|\
         104,104,104,104,undef,101,101,undef,233,8364,128512,56832,55296,56320,50,121,128512,\
         121,33,104,128512|\
         h,h,h,h,o,h,undef,e,e,o,undef,undef,é,55357,56832,8,z,b,z,!,l|\
         A,0,127,128,€,A,AB,C"
    );
}

#[test]
fn leaf_date_number_array_and_mut_shortcuts_match_v8() {
    let source = r#"(() => {
      const errName = (f) => { try { f(); return "ok"; } catch (e) { return e.name; } };
      const show = (v) => v === undefined ? "undef" : String(v);

      class SubDate extends Date {}
      const d1 = new Date(12345);
      const d2 = new Date(1710510300000);
      const dNan = new Date(NaN);
      const sd = new SubDate(54321);
      const dShadow = new Date(10);
      dShadow.getTime = () => 99;
      const dateRes = [
        d1.getTime(), d1.valueOf(), d2.getTime(), dNan.getTime(),
        sd.getTime(), sd.valueOf(), dShadow.getTime(),
        Date.prototype.getTime.call(d1),
        errName(() => Date.prototype.getTime.call({})),
      ];

      const numRes = [
        Number.isFinite(), Number.isFinite(undefined), Number.isFinite(1), Number.isFinite(1.5),
        Number.isFinite(NaN), Number.isFinite(Infinity), Number.isFinite("1"),
        Number.isFinite(null),
        Number.isInteger(), Number.isInteger(1), Number.isInteger(1.0), Number.isInteger(1.5),
        Number.isInteger(2 ** 53), Number.isInteger(Infinity), Number.isInteger("1"),
        Number.isNaN(), Number.isNaN(NaN), Number.isNaN(1), Number.isNaN("NaN"),
        isFinite(), isFinite(undefined), isFinite(null), isFinite(true), isFinite(1),
        isFinite(1.5), isFinite(NaN), isFinite(Infinity), isFinite("1"),
        isNaN(), isNaN(undefined), isNaN(null), isNaN(false), isNaN(1),
        isNaN(NaN), isNaN("NaN"), isNaN("1"),
      ];

      class SubArr extends Array {}
      const rev = Proxy.revocable([], {});
      rev.revoke();
      const ia = Array.isArray;
      const arrCheckRes = [
        Array.isArray(), Array.isArray(null), Array.isArray(1), Array.isArray([]),
        Array.isArray({}), Array.isArray(new SubArr()), Array.isArray(new Proxy([], {})),
        ia([]), ia({}), errName(() => Array.isArray(rev.proxy)),
      ];

      const obj = { k: 1 };
      const valOfRes = [
        obj.valueOf() === obj,
        typeof Object.prototype.valueOf.call(5),
        errName(() => Object.prototype.valueOf.call(null)),
      ];

      class SubWS extends WeakSet {}
      const ws = new WeakSet(), sws = new SubWS(), k1 = {}, k2 = {};
      const wsShadow = new WeakSet();
      wsShadow.has = () => "own";
      const wsRes = [
        ws.has(k1), ws.add(k1) === ws, ws.has(k1), ws.has(k2), ws.has(1), ws.has(),
        sws.add(k1) === sws, sws.has(k1), wsShadow.has(k1),
        WeakSet.prototype.has.call(ws, k1),
        errName(() => ws.add(1)),
        errName(() => ws.add()),
        errName(() => WeakSet.prototype.has.call({}, k1)),
      ];

      const a1 = [1, 2];
      const a2 = [1.5, 2.5];
      const a3 = ["a", "b"];
      const a4 = [42];
      const aEmpty = [];
      const aHole = [1, ,];
      const aSub = new SubArr(7, 8);
      const aFrozen = Object.freeze([1]);
      const aLike = { length: 2, 0: "x", 1: "y" };
      const ppRes = [
        a1.push(3), a1.pop(), a1.push(4, 5), a1.push(),
        a2.pop(), a3.pop(), a4.pop(), aEmpty.pop(), aHole.pop(),
        aSub.push(9), aSub.pop(),
        Array.prototype.pop.call(aLike), aLike.length,
        errName(() => aFrozen.push(2)),
        errName(() => aFrozen.pop()),
      ];

      const sym = Symbol("s");
      const ho = { a: 1, [sym]: 2, 0: 3 };
      const hoShadow = { a: 1, hasOwnProperty: () => "own" };
      const hoRes = [
        ho.hasOwnProperty("a"), ho.hasOwnProperty("toString"), ho.hasOwnProperty(sym),
        ho.hasOwnProperty(0), ho.hasOwnProperty(), hoShadow.hasOwnProperty("a"),
        Object.hasOwn(ho, "a"), Object.hasOwn(ho, "toString"), Object.hasOwn({ undefined: 1 }),
        errName(() => Object.prototype.hasOwnProperty.call(null, "a")),
      ];

      return [
        dateRes.map(show).join(","),
        numRes.map(show).join(","),
        arrCheckRes.map(show).join(","),
        valOfRes.map(show).join(","),
        wsRes.map(show).join(","),
        ppRes.map(show).join(","),
        hoRes.map(show).join(","),
      ].join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "12345,12345,1710510300000,NaN,54321,54321,99,12345,TypeError|\
         false,false,true,true,false,false,false,false,false,true,true,false,true,false,false,\
         false,true,false,false,false,false,true,true,true,true,false,false,true,true,true,\
         false,false,false,true,true,false|\
         false,false,false,true,false,true,true,true,false,TypeError|\
         true,object,TypeError|\
         false,true,true,false,false,false,true,true,own,true,TypeError,TypeError,TypeError|\
         3,3,4,4,2.5,b,42,undef,undef,3,9,y,1,TypeError,TypeError|\
         true,false,true,true,false,own,true,false,true,TypeError"
    );
}

#[test]
fn monkey_patching_bypasses_new_direct_shortcuts() {
    let source = r#"(() => {
      const d = new Date(100), ws = new WeakSet(), k = {}, arr = [1, 2];
      ws.add(k);
      for (let i = 0; i < 100; i++) {
        "abc".charAt(1);
        "abc".codePointAt(1);
        "abc".at(-1);
        d.getTime();
        Number.isFinite(i);
        Array.isArray(arr);
        ws.has(k);
        arr.push(i);
        arr.pop();
      }
      const orig = [
        String.prototype.charAt,
        String.prototype.codePointAt,
        String.prototype.at,
        Date.prototype.getTime,
        Number.isFinite,
        Array.isArray,
        WeakSet.prototype.has,
        Array.prototype.pop,
      ];
      String.prototype.charAt = () => "CA";
      String.prototype.codePointAt = () => 11;
      String.prototype.at = () => "AT";
      Date.prototype.getTime = () => 22;
      Number.isFinite = () => 33;
      Array.isArray = () => 44;
      WeakSet.prototype.has = () => 55;
      Array.prototype.pop = () => 66;
      const out = [
        "abc".charAt(1),
        "abc".codePointAt(1),
        "abc".at(-1),
        d.getTime(),
        Number.isFinite(1),
        Array.isArray(arr),
        ws.has(k),
        arr.pop(),
      ].join("|");
      [
        String.prototype.charAt,
        String.prototype.codePointAt,
        String.prototype.at,
        Date.prototype.getTime,
        Number.isFinite,
        Array.isArray,
        WeakSet.prototype.has,
        Array.prototype.pop,
      ] = orig;
      return out;
    })()"#;
    assert_eq!(eval(source), "CA|11|AT|22|33|44|55|66");
}

#[cfg(feature = "local-math-cold")]
#[test]
fn unary_math_shortcuts_match_v8_and_handle_fallbacks() {
    let source = r#"(() => {
      const show = (v) => Object.is(v, -0) ? "-0" : String(v);
      const errName = (fn) => { try { fn(); return "ok"; } catch (e) { return e.name; } };
      const s = Math.sin;
      let calls = 0;
      const box = { valueOf() { calls++; return 0; } };
      const extra = { valueOf() { throw new Error("extra"); } };
      const saved = Math.sin;
      Math.sin = () => 99;
      const replaced = Math.sin(0);
      Math.sin = saved;
      const restored = Math.sin(0);
      const out = [
        Math.sin(0), Math.sin(-0), Math.sin(NaN), Math.sin(Infinity), Math.sin(-Infinity), Math.sin(),
        Math.cos(0), Math.cos(-0), Math.cos(NaN), Math.cos(Infinity), Math.cos(-Infinity), Math.cos(),
        Math.tan(0), Math.tan(-0), Math.tan(Infinity),
        Math.asin(0), Math.asin(-0), Math.asin(2),
        Math.acos(1), Math.acos(2),
        Math.atan(0), Math.atan(-0),
        Math.exp(0), Math.exp(-Infinity), Math.exp(Infinity),
        Math.expm1(0), Math.expm1(-0), Math.expm1(-Infinity),
        Math.log(1), Math.log(0), Math.log(-1),
        Math.log1p(0), Math.log1p(-0), Math.log1p(-1),
        Math.log10(1), Math.log10(100), Math.log10(0),
        Math.log2(1), Math.log2(8), Math.log2(0),
        Math.cbrt(0), Math.cbrt(-0), Math.cbrt(8), Math.cbrt(-27),
        Math.sinh(0), Math.sinh(-0), Math.cosh(0), Math.tanh(0), Math.tanh(-0), Math.tanh(Infinity),
        Math.asinh(0), Math.asinh(-0), Math.acosh(1), Math.acosh(0), Math.atanh(0), Math.atanh(-0), Math.atanh(1),
        Math.fround(0), Math.fround(-0), Math.fround(1.5), Math.fround(Infinity), Math.fround(NaN),
        Math.sign(0), Math.sign(-0), Math.sign(5), Math.sign(-5), Math.sign(NaN), Math.sign(Infinity), Math.sign(-Infinity), Math.sign(),
        s(-0), Math.sin.call(null, -0), Math.cos.apply(null, [0]), Math.sin(0, extra),
        Math.cos(box), calls,
        Math.sin("0"), Math.cos(null), Math.sign(true), Math.sign(false), Math.sin(undefined),
        errName(() => Math.sin(1n)), errName(() => Math.cos(Symbol())),
        replaced, restored,
      ];
      return out.map(show).join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "0|-0|NaN|NaN|NaN|NaN|1|1|NaN|NaN|NaN|NaN|0|-0|NaN|0|-0|NaN|0|NaN|0|-0|\
         1|0|Infinity|0|-0|-1|0|-Infinity|NaN|0|-0|-Infinity|0|2|-Infinity|0|3|-Infinity|\
         0|-0|2|-3|0|-0|1|0|-0|1|0|-0|0|NaN|0|-0|Infinity|0|-0|1.5|Infinity|NaN|\
         0|-0|1|-1|NaN|1|-1|NaN|-0|-0|1|0|1|1|0|1|1|0|NaN|TypeError|TypeError|99|0"
    );
}

#[cfg(feature = "local-math-cold")]
#[test]
fn unary_math_shortcuts_agree_with_reflect_apply() {
    let source = r#"(() => {
      const names = [
        "acos", "acosh", "asin", "asinh", "atan", "atanh", "cbrt", "cos", "cosh",
        "exp", "expm1", "fround", "log", "log1p", "log10", "log2", "sin", "sinh",
        "tan", "tanh", "sign",
      ];
      const inputs = [0, -0, 1, -1, 0.5, -0.5, 2, 18, 1000, 1e20, NaN, Infinity, -Infinity];
      let bad = 0;
      for (const name of names) {
        const fn = Math[name];
        for (const x of inputs) {
          const ref = Reflect.apply(fn, Math, [x]);
          if (!Object.is(fn(x), ref)) bad++;
          if (!Object.is(fn.call(null, x), ref)) bad++;
        }
      }
      for (const x of inputs) {
        if (!Object.is(Math.sin(x), Reflect.apply(Math.sin, Math, [x]))) bad++;
        if (!Object.is(Math.cos(x), Reflect.apply(Math.cos, Math, [x]))) bad++;
      }
      return bad;
    })()"#;
    assert_eq!(eval(source), "0");
}

#[cfg(feature = "local-math-cold")]
#[test]
fn unary_math_shortcuts_take_no_builtin_call() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            function spin(n) {
                let sum = 0;
                for (let i = 0; i < n; i++) {
                    sum += Math.sin(i) + Math.cos(i) + Math.tan(i);
                    sum += Math.asin(0.5) + Math.acos(0.5) + Math.atan(i);
                    sum += Math.exp(0.5) + Math.expm1(0.5);
                    sum += Math.log(i + 1) + Math.log1p(i) + Math.log10(i + 1) + Math.log2(i + 1);
                    sum += Math.cbrt(i) + Math.sinh(0.5) + Math.cosh(0.5) + Math.tanh(0.5);
                    sum += Math.asinh(i) + Math.acosh(i + 1) + Math.atanh(0.5);
                    sum += Math.fround(i + 0.25) + Math.sign(i - 5);
                }
                return sum;
            }
            "#,
        )
        .expect("setup");
    engine.eval_script("spin(2)").expect("warm");
    let before = total(Event::BuiltinCall);
    let first = engine.eval_script("spin(10)").expect("spin");
    assert_eq!(total(Event::BuiltinCall) - before, 0);
    let second = engine.eval_script("spin(10)").expect("spin repeat");
    assert_eq!(first, second);

    let fb_before = total(Event::BuiltinCall);
    let fb = engine
        .eval_script("var calls = 0; Math.sin({ valueOf() { calls++; return 0; } }); calls")
        .expect("fallback");
    assert_eq!(fb, "1");
    assert!(total(Event::BuiltinCall) > fb_before);
}

#[test]
fn direct_map_copy_and_split_shortcuts_match_v8_across_edge_cases() {
    let source = r#"(() => {
      const errName = (fn) => { try { fn(); return "ok"; } catch (e) { return e.name; } };
      let sp = [];
      for (let i = 0; i < 400; i++) sp = "a,b,c,d".split(",");
      sp.push("x");
      const sp2 = "a,b,c,d".split(",");
      const spZero = "a,b".split(",", 0);
      const spNone = "a,b".split();
      const spLim = "a,b,c".split(",", 2, 99);
      const spUndef = "a,b".split(",", undefined);
      const spCall = String.prototype.split.call("a,b", ",");
      const spApply = String.prototype.split.apply("a,b", [","]);
      const spNum = String.prototype.split.call(123, "2");
      const o3 = { a: 1, b: 2, c: 3 };
      let ks = [];
      for (let i = 0; i < 400; i++) ks = Object.keys(o3);
      ks.push("z");
      const ks2 = Object.keys(o3);
      const ok = Object.keys;
      const ksDet = ok(o3);
      const ksCall = Object.keys.call(Object, o3);
      const ksApply = Object.keys.apply(Object, [o3]);
      const ksExtra = Object.keys(o3, 123);
      const ksEmpty = Object.keys({});
      let en = [];
      for (let i = 0; i < 1000; i++) en = Object.entries(o3);
      en[0][1] = 999;
      en.push(["z", 0]);
      const en2 = Object.entries(o3);
      const oe = Object.entries;
      const enDet = oe(o3);
      const enCall = Object.entries.call(Object, o3);
      const en2p = Object.entries({ x: 10, y: 20 });
      const en4p = Object.entries({ a: 1, b: 2, c: 3, d: 4 });
      const enGet = Object.entries({ get a() { return 42; } });
      const a4 = [1, 2, 3, 4];
      let sl = [];
      for (let i = 0; i < 400; i++) sl = a4.slice(1);
      const slAll = a4.slice();
      const slMid = a4.slice(1, 3, 99);
      const slRev = a4.slice(3, 1);
      const slNeg = a4.slice(-2);
      const slOob = a4.slice(-100, -50);
      const slHi = a4.slice(10);
      const slCopy4 = a4.slice(0);
      const slStr = a4.slice("1");
      const slCall = Array.prototype.slice.call(a4, 1);
      const slInl = [7, 8].slice(1);
      const slArgs = (function() { return Array.prototype.slice.call(arguments, 1); })(10, 20, 30);
      let cc = [];
      for (let i = 0; i < 400; i++) cc = a4.concat(a4);
      const ccInl = [1, 2].concat([3]);
      const cc5 = [1, 2, 3].concat([4, 5]);
      const cc2args = [1].concat([2], [3]);
      const cc0args = [1, 2].concat();
      const ccPrim = [1, 2].concat(3);
      const ccCall = Array.prototype.concat.call([1, 2], [3, 4]);
      const ccApply = Array.prototype.concat.apply([1, 2], [[3, 4]]);
      const out = [
        sp2.join("-"), spZero.length, spNone.join("-"), spLim.join("-"), spUndef.join("-"),
        spCall.join("-"), spApply.join("-"), spNum.join("-"),
        ks2.join("-"), ksDet.join("-"), ksCall.join("-"), ksApply.join("-"), ksExtra.join("-"),
        ksEmpty.length, errName(() => Object.keys()), errName(() => Object.keys(null)),
        en2.map(p => p.join(":")).join(","), enDet.length, enCall.length,
        en2p.map(p => p.join(":")).join(","), en4p.length, enGet[0].join(":"),
        errName(() => Object.entries()),
        sl.join("-"), slAll.join("-"), slMid.join("-"), slRev.length, slNeg.join("-"),
        slOob.length, slHi.length, slCopy4.join("-"), slStr.join("-"), slCall.join("-"),
        slInl.join("-"), slArgs.join("-"),
        cc.join("-"), ccInl.join("-"), cc5.join("-"), cc2args.join("-"), cc0args.join("-"),
        ccPrim.join("-"), ccCall.join("-"), ccApply.join("-"),
      ];
      return out.join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "a-b-c-d|0|a,b|a-b|a-b|a-b|a-b|1-3|a-b-c|a-b-c|a-b-c|a-b-c|a-b-c|0|\
         TypeError|TypeError|a:1,b:2,c:3|3|3|x:10,y:20|4|a:42|TypeError|\
         2-3-4|1-2-3-4|2-3|0|3-4|0|0|1-2-3-4|2-3-4|2-3-4|8|20-30|\
         1-2-3-4-1-2-3-4|1-2-3|1-2-3-4-5|1-2-3|1-2|1-2-3|1-2-3-4|1-2-3-4"
    );
}

#[test]
fn direct_map_copy_and_split_shortcuts_take_no_builtin_calls() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            const o = { a: 1, b: 2, c: 3 };
            const a = [1, 2, 3, 4];
            function spin(n) {
              let s = 0;
              for (let i = 0; i < n; i++) {
                s += "a,b,c,d".split(",").length;
                s += Object.keys(o).length;
                s += Object.entries(o).length;
                s += a.slice(1).length;
                s += a.concat(a).length;
              }
              return s;
            }
            spin(20);
            "#,
        )
        .expect("warm");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(400)").expect("spin"), "8400");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    }
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn plain_json_stringify_needs_no_call_and_the_rest_falls_back() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            var plain = { a: 1, b: [1, 2], c: "x" };
            function spin(n) {
              let size = 0;
              for (let i = 0; i < n; i++) {
                size += JSON.stringify(plain).length + JSON.stringify(plain, null).length;
              }
              return size;
            }
            spin(400);
            "#,
        )
        .expect("warm");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(400)").expect("spin"), "20000");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    }
    let source = r#"(() => {
      const errName = (fn) => { try { return String(fn()); } catch (e) { return e.name; } };
      const loop = {};
      loop.self = loop;
      const calls = [];
      const custom = { toJSON(key) { calls.push(key); return 7; } };
      return [
        JSON.stringify(undefined), JSON.stringify(), JSON.stringify(() => 1),
        JSON.stringify(custom), calls.length,
        JSON.stringify({ a: 1, b: 2 }, ["b"]),
        JSON.stringify({ a: 1 }, (k, v) => k === "a" ? v + 1 : v),
        JSON.stringify([1], null, 1).length,
        errName(() => JSON.stringify(loop)), errName(() => JSON.stringify(1n)),
      ].join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "|||7|1|{\"b\":2}|{\"a\":2}|6|TypeError|TypeError"
    );
}

#[test]
fn direct_json_parse_shortcut_and_small_uint_paths_match_v8() {
    let source = r#"(() => {
      const errName = (fn) => { try { fn(); return "ok"; } catch (e) { return e.name; } };
      const t = "{\"a\":1,\"b\":[1,2,3],\"c\":\"text\"}";
      let last;
      for (let i = 0; i < 400; i++) last = JSON.parse(t);
      const z = JSON.parse(
        "{\"a\":0,\"b\":[0,999999999,1000000000,2147483647,2147483648,-0,-5,1.5,1e2],\"c\":\"ok\"}"
      );
      const rev = JSON.parse("{\"a\":1,\"b\":[1,2,3]}", (k, v) => typeof v === "number" ? v * 10 : v);
      const callRes = JSON.parse.call(JSON, t);
      const det = JSON.parse;
      const detRes = det(t);
      const out = [
        last.a, last.b.join("-"), last.c,
        z.a, Object.is(z.b[5], -0),
        z.b.map(v => Object.is(v, -0) ? "-0" : String(v)).join(","), z.c,
        rev.a, rev.b.join("-"),
        callRes.a, detRes.b.length,
        JSON.parse(123),
        errName(() => JSON.parse()),
        errName(() => JSON.parse("{\"a\":01}")),
        errName(() => JSON.parse("[01]")),
        errName(() => JSON.parse("[1x]")),
        errName(() => JSON.parse("{\"a\":1x}")),
        errName(() => JSON.parse("[1.]")),
      ];
      return out.join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "1|1-2-3|text|0|true|0,999999999,1000000000,2147483647,2147483648,-0,-5,1.5,100|\
         ok|10|10-20-30|1|3|123|SyntaxError|SyntaxError|SyntaxError|SyntaxError|SyntaxError|SyntaxError"
    );
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "const t = '{\"a\":1,\"b\":[1,2,3],\"c\":\"text\"}'; \
             function run(n) { let s = 0; for (let i = 0; i < n; i++) s += JSON.parse(t).a; return s; } \
             run(20);",
        )
        .expect("warm");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("run(200)").expect("run"), "200");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    }
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn hot_parse_int_fast_path_and_fallbacks_match_v8() {
    let source = r#"(() => {
      const show = (v) => Object.is(v, -0) ? "-0" : String(v);
      return [
        parseInt(),
        parseInt("42px", 10),
        parseInt("42px"),
        parseInt("42px", 0),
        parseInt("42px", undefined),
        parseInt(42),
        parseInt(-2147483648, 10),
        parseInt(0, 0),
        parseInt(""),
        parseInt("7", 10),
        parseInt("a", 10),
        parseInt("0x10"),
        parseInt("0x10", 10),
        parseInt(" -42", 10),
        parseInt("1000000000", 10),
        parseInt("42", -0),
        parseInt("101", 2),
        Number.parseInt("99px", 10),
        parseInt.call(null, "123px", 10),
      ].map(show).join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "NaN|42|42|42|42|42|-2147483648|0|NaN|7|NaN|16|0|-42|1000000000|42|5|99|123"
    );
}

#[test]
fn date_format_inline_rounds_and_pad_start_fast_paths() {
    assert_eq!(
        eval(
            r#"(() => {
                const fmt = (d) => [d.getDate(), d.getMonth() + 1]
                    .map((n) => String(n).padStart(2, "0")).join("/");
                return [fmt(new Date(2024, 0, 5)), fmt(new Date(2024, 11, 25))].join("|");
            })()"#
        ),
        "05/01|25/12"
    );
    assert_eq!(
        eval(
            r#"(() => {
                const out = [];
                for (const a of [[1], [1, 2], [1, 2, 3]]) {
                    out.push(a.map((x) => x * 2).join(','));
                    out.push(a.filter((x) => x % 2 === 1).join(','));
                    let sum = 0;
                    a.forEach((x) => { sum += x; });
                    out.push(String(sum));
                    out.push(String(a.reduce((acc, x) => acc + x, 0)));
                }
                const m = [1, 2, 3];
                const mapRes = m.map((x, i) => { if (i === 0) m.length = 1; return x; });
                const f = [1, 2, 3];
                const filterRes = f.filter((x, i) => { if (i === 0) f.length = 1; return true; });
                const each = [1, 2, 3];
                const seen = [];
                each.forEach((x, i) => { seen.push(x); if (i === 0) each.length = 1; });
                const r = [1, 2, 3];
                const reduceRes = r.reduce((acc, x, i) => {
                    if (i === 0) r.length = 1;
                    return acc + x;
                }, 0);
                out.push(mapRes.join(','));
                out.push(filterRes.join(','));
                out.push(seen.join(','));
                out.push(String(reduceRes));
                return out.join('|');
            })()"#
        ),
        "2|1|1|1|2,4|1|3|3|2,4,6|1,3|6|6|1,,|1|1|1"
    );
    assert_eq!(
        eval(
            r#"(() => {
                const origPad = String.prototype.padStart;
                const origJoin = Array.prototype.join;
                const origString = String;
                const log = [];
                let result = '';
                try {
                    const base = [
                        "5".padStart(2, "0"),
                        "a".padStart(2),
                        "15".padStart(2, "0"),
                        "5".padStart(5, "ab"),
                        "5".padStart(4, ""),
                        "x".padStart(3, "\u00e9") === "\u00e9\u00e9x",
                        "x".padStart(3, "\u20ac") === "\u20ac\u20acx",
                    ].join('|');
                    String.prototype.padStart = function() { log.push('pad'); return 'P'; };
                    Array.prototype.join = function() { log.push('join'); return 'J'; };
                    String = function(x) { log.push('string'); return 'S' + x; };
                    const p = "5".padStart(2, "0");
                    const j = [1, 2].join("/");
                    const s = String(5);
                    result = base + '#' + p + '|' + j + '|' + s + '|'
                        + log[0] + ':' + log[1] + ':' + log[2];
                } finally {
                    String.prototype.padStart = origPad;
                    Array.prototype.join = origJoin;
                    String = origString;
                }
                return result;
            })()"#
        ),
        "05| a|15|abab5|5|true|true#P|J|S5|pad:join:string"
    );

    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
                var when = new Date(2024, 11, 25);
                function fmt(d) {
                    return [d.getDate(), d.getMonth() + 1]
                        .map((n) => String(n).padStart(2, "0")).join("/");
                }
                fmt(when);
            "#,
        )
        .expect("setup");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("fmt(when)").expect("fmt"), "25/12");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    } else {
        assert_eq!(engine.eval_script("fmt(when)").expect("fmt"), "25/12");
    }
}

#[test]
fn array_fill_direct_shortcut_semantics_and_zero_calls() {
    assert_eq!(
        eval(
            r#"(() => {
                const out = [];
                const full = new Array(16).fill(0);
                out.push(full.length, full.every((v) => v === 0));
                out.push([1, 2, 3, 4, 5].fill(9, 1, 3).join(','));
                out.push([1, 2, 3, 4, 5].fill(7, -2).join(','));
                out.push([1, 2, 3, 4, 5].fill(7, 1, -1).join(','));
                out.push([1, 2, 3].fill(9, 2, 1).join(','));
                out.push([1, 2, 3].fill(4, undefined, undefined).join(','));
                const undef = [1, 2, 3].fill();
                out.push(undef.every((v) => v === undefined));
                const inl = [1, 2, 3]; inl.fill(5); out.push(inl.join(','));
                const inlf = [1, 2]; inlf.fill(1.5); out.push(inlf.join(','));
                const inlv = ["x"]; inlv.fill("y"); out.push(inlv.join(','));
                const pi = [1, 2, 3, 4]; pi.fill(7); out.push(pi.join(','));
                const pf = [1.5, 2.5, 3.5]; pf.fill(4.5); out.push(pf.join(','));
                const pv = ["a", "b", "c"]; pv.fill("z"); out.push(pv.join(','));
                out.push([].fill(1).length);
                const big = new Array(128).fill(7);
                out.push(big.length, big[0], big[127], big.every((v) => v === 7));
                return out.join('|');
            })()"#
        ),
        "16|true|1,9,9,4,5|1,2,3,7,7|1,7,7,7,5|1,2,3|4,4,4|true|5,5,5|1.5,1.5|\
         y|7,7,7,7|4.5,4.5,4.5|z,z,z|0|128|7|7|true"
    );
    assert_eq!(
        eval(
            r#"(() => {
                const err = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };
                const sealed = err(() => Object.seal(new Array(4)).fill(0));
                const frozen = err(() => Object.freeze(new Array(4)).fill(0));
                const prevented = err(() => Object.preventExtensions(new Array(4)).fill(0));
                function mk() { return [1, 2, 3]; }
                const a = mk(), b = mk(), c = mk();
                a.fill(9);
                const shared = [a.join(','), b.join(','), c.join(','), mk().join(',')].join('|');
                const desc = Object.getOwnPropertyDescriptor(Array.prototype, '1');
                const plog = [];
                let protoResult = '';
                Object.defineProperty(Array.prototype, '1', {
                    configurable: true,
                    set(v) { plog.push('set:' + v); },
                });
                try {
                    const pa = new Array(3);
                    pa.fill(7);
                    protoResult = [String(pa[0]), String(pa[1]), String(pa[2]), plog.join(',')]
                        .join('|');
                } finally {
                    if (desc) Object.defineProperty(Array.prototype, '1', desc);
                    else delete Array.prototype[1];
                }
                const vlog = [];
                const va = [1, 2, 3, 4];
                va.fill(9, { valueOf() { vlog.push('s'); return 1; } },
                    { valueOf() { vlog.push('e'); return 3; } });
                const valOf = va.join(',') + '|' + vlog.join(':');
                const s = [];
                s[100000] = 1;
                s.fill(5, 99999, 100001);
                const sparse = [s.length, s[99999], s[100000], String(s[100001])].join('|');
                const like = { length: 3 };
                Array.prototype.fill.call(like, 7);
                const arrayLike = [like.length, like[0], like[1], like[2]].join('|');
                const origFill = Array.prototype.fill;
                let patched = '';
                try {
                    Array.prototype.fill = function() { return 'patched'; };
                    patched = [1, 2, 3].fill(9);
                } finally {
                    Array.prototype.fill = origFill;
                }
                return [sealed, frozen, prevented, shared, protoResult, valOf, sparse,
                    arrayLike, patched].join('#');
            })()"#
        ),
        "TypeError#TypeError#TypeError#9,9,9|1,2,3|1,2,3|1,2,3#7|undefined|7|set:7\
         #1,9,9,4|s:e#100001|5|5|undefined#3|7|7|7#patched"
    );

    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
                var fillArrays = [];
                for (var i = 0; i < 8; i++) {
                    var a = new Array(16);
                    var obj = { id: i };
                    var str = 's' + i + '_xxxxxxxx';
                    a.fill(obj, 0, 8);
                    a.fill(str, 8, 16);
                    fillArrays.push(a);
                }
                0
            "#,
        )
        .expect("fill gc setup");
    for round in 0..3 {
        engine
            .eval_script(
                r#"
                    (() => {
                        for (let i = 0; i < 12; i++) {
                            const d = new Array(4);
                            d.fill({ n: i });
                        }
                        return 0;
                    })()
                "#,
            )
            .expect("fill churn");
        engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
        engine.realm_mut().vm.heap.complete_sweep();
        assert!(
            engine.realm().vm.heap.miscounted().is_empty(),
            "fill young round {round}"
        );
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        engine.realm_mut().vm.heap.complete_sweep();
        assert!(
            engine.realm().vm.heap.miscounted().is_empty(),
            "fill full round {round}"
        );
    }
    assert_eq!(
        engine
            .eval_script(
                r#"(() => {
                    for (let i = 0; i < 8; i++) {
                        const a = fillArrays[i];
                        const str = 's' + i + '_xxxxxxxx';
                        if (a[0].id !== i || a[7].id !== i
                            || a[8] !== str || a[15] !== str) {
                            return 'bad ' + i;
                        }
                    }
                    return 'ok';
                })()"#
            )
            .expect("fill gc check"),
        "ok"
    );
    engine
        .eval_script(
            r#"
                var fillArr = new Array(16);
                function fillLoop(n) {
                    let sum = 0;
                    for (let i = 0; i < n; i++) {
                        const a = new Array(16).fill(0);
                        fillArr.fill(3, 2, 10);
                        sum += a.length + a[0] + a[15] + fillArr[2] + fillArr[9];
                    }
                    return sum;
                }
                fillLoop(2);
            "#,
        )
        .expect("fill loop setup");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("fillLoop(8)").expect("fill loop"), "176");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    } else {
        assert_eq!(engine.eval_script("fillLoop(4)").expect("fill loop"), "88");
    }
}
