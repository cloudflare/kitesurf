// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
