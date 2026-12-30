// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::{format, vec};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn proxy_constructor_through_reflect_construct_uses_new_target_without_mutating() {
    let rows: &[(&str, &str)] = &[
        (
            "var t = {}, X = function() {}; var proto = X.prototype; \
             var p = Reflect.construct(Proxy, [t, {}], X); \
             [Object.getPrototypeOf(t) === Object.prototype, \
              Object.getPrototypeOf(p) === Object.prototype, X.prototype === proto, \
              p instanceof X].join('|')",
            "true|true|true|false",
        ),
        (
            "var t = {}, log = []; \
             var p = Reflect.construct(Proxy, [t, { get: function (o, k) { log.push(k); return 7; } }], Array); \
             [p.x, Object.getPrototypeOf(p) === Object.prototype, \
              Object.getPrototypeOf(t) === Object.prototype, log.join()].join('|')",
            "7|true|true|x",
        ),
        (
            "var t = { a: 1 }; var proto = {}; \
             var X = function () {}; X.prototype = proto; \
             var p = Reflect.construct(Proxy, [t, {}], X); \
             [Object.getPrototypeOf(t) === Object.prototype, \
              Object.getPrototypeOf(p) === Object.prototype, \
              Object.getPrototypeOf(X) === Function.prototype, X.prototype === proto].join('|')",
            "true|true|true|true",
        ),
        (
            "var t = {}, X = function () {}.bind(null); var reads = 0; \
             Object.defineProperty(X, 'prototype', { get: function () { reads++; return {}; } }); \
             Reflect.construct(Proxy, [t, {}], X); [reads, Object.getPrototypeOf(t) === Object.prototype].join('|')",
            "0|true",
        ),
        (
            "var t = {}, p = new Proxy(t, {}); \
             [Object.getPrototypeOf(p) === Object.prototype, \
              Object.getPrototypeOf(t) === Object.prototype, Reflect.get(p, 'missing')].join('|')",
            "true|true|",
        ),
        (
            "var threw = false; try { Proxy({}, {}); } catch (e) { threw = e instanceof TypeError; } \
             var threw2 = false; try { Reflect.construct(Proxy, [1, {}], Array); } catch (e) { threw2 = e instanceof TypeError; } \
             [threw, threw2].join('|')",
            "true|true",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn a_descriptor_trap_may_hide_that_a_configurable_property_is_writable() {
    let source = "function read(config, target) { \
           var t = Object.defineProperty({}, 'a', { value: 1, writable: true, configurable: target }); \
           var p = new Proxy(t, { getOwnPropertyDescriptor: () => \
             ({ value: 1, enumerable: false, configurable: config }) }); \
           try { return Object.getOwnPropertyDescriptor(p, 'a').writable; } \
           catch (e) { return e.name; } } \
         [read(true, true), read(false, false), read(false, true), read(true, false)].join()";
    assert_eq!(
        crate::eval_fresh(source).expect("trap"),
        "false,TypeError,TypeError,TypeError"
    );
}

#[test]
fn reflect_define_property_converts_attributes_to_booleans() {
    let source = "const o = {}; \
        Reflect.defineProperty(o, 'a', { value: 1, writable: 1, enumerable: '', configurable: {} }); \
        const d = Object.getOwnPropertyDescriptor(o, 'a'); \
        [d.writable, d.enumerable, d.configurable].join()";
    let actual = crate::eval_fresh(source).expect("define");
    assert_eq!(actual, "true,false,true");
}

#[test]
fn traps_are_found_and_checked_for_every_kind_of_handler_and_target() {
    let rows: &[(&str, &str)] = &[
        ("new Proxy({ a: 1 }, { get: () => 2 }).a", "2"),
        (
            "new Proxy({}, { get: (t, k) => k + '!' }).missing",
            "missing!",
        ),
        ("new Proxy({}, Object.create({ get: (t, k) => k })).x", "x"),
        (
            "new Proxy({}, new (class { get(t, k) { return k + this.tag } tag = '?' })).x",
            "x?",
        ),
        ("new Proxy({}, { get get() { return () => 5 } }).x", "5"),
        (
            "const log = []; const p = new Proxy({ a: 1 }, new Proxy({}, { get: (t, k) => { \
                 log.push(k) } })); \
             p.a; p.a = 2; [p.a, log].join()",
            "2,get,set,getOwnPropertyDescriptor,defineProperty,get",
        ),
        ("new Proxy({ a: 1 }, { get: undefined, set: null }).a", "1"),
        (
            "new Proxy([1, 2], { get: (t, k) => (k === 'length' ? 5 : t[k]) }).length",
            "5",
        ),
        (
            "new Proxy(function f() {}, { get: () => 'any' }).prototype",
            "any",
        ),
        (
            "const t = Object.defineProperty({}, 'a', { value: 1, writable: true }); \
             new Proxy(t, { get: () => 2 }).a",
            "2",
        ),
        (
            "const p = new Proxy({ a: 1 }, { set(t, k, v) { t[k] = v * 2; return true } }); p.a = \
                 4; p.b = 5; \
             [p.a, p.b].join()",
            "8,10",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
    for source in [
        "new Proxy(Object.freeze({ a: 1 }), { get: () => 2 }).a",
        "new Proxy(Object.freeze([1]), { get: () => 2 })[0]",
        "new Proxy(Object.freeze([1]), { get: () => 2 }).length",
        "new Proxy(Object.defineProperty({}, 'a', { set() {} }), { get: () => 2 }).a",
        "'use strict'; new Proxy(Object.freeze({ a: 1 }), { set: () => true }).a = 2",
        "'use strict'; new Proxy({ a: 1 }, { set: () => false }).a = 2",
        "new Proxy({}, { get: 1 }).a",
        "const { proxy, revoke } = Proxy.revocable({}, {}); revoke(); proxy.a",
    ] {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, crate::error::ErrorKind::TypeError, "{source}");
    }
}

#[test]
fn proxy_invariant_messages_match_v8() {
    let cases: &[(&str, &str)] = &[
        (
            "var t = {}; Object.defineProperty(t, 'x', { value: 1, writable: false, configurable: false }); \
             Reflect.get(new Proxy(t, { get: function () { return 2; } }), 'x')",
            "'get' on proxy: property 'x' is a read-only and non-configurable data property on the proxy target but the proxy did not return its actual value (expected '1' but got '2')",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'x', { get: undefined, set: undefined, configurable: false }); \
             Reflect.get(new Proxy(t, { get: function () { return 2; } }), 'x')",
            "'get' on proxy: property 'x' is a non-configurable accessor property on the proxy target and does not have a getter function, but the trap did not return 'undefined' (got '2')",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'prototype', { value: 1, writable: false, configurable: false }); \
             Reflect.set(new Proxy(t, { set: function () { return true; } }), 'prototype', 2)",
            "'set' on proxy: trap returned truish for property 'prototype' which exists in the proxy target as a non-configurable and non-writable data property with a different value",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'x', { get: function () { return 1; }, configurable: false }); \
             Reflect.set(new Proxy(t, { set: function () { return true; } }), 'x', 2)",
            "'set' on proxy: trap returned truish for property 'x' which exists in the proxy target as a non-configurable and non-writable accessor property without a setter",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'x', { value: 1, configurable: false }); \
             Reflect.has(new Proxy(t, { has: function () { return false; } }), 'x')",
            "'has' on proxy: trap returned falsish for property 'x' which exists in the proxy target as non-configurable",
        ),
        (
            "var t = Object.preventExtensions({ x: 1 }); \
             Reflect.has(new Proxy(t, { has: function () { return false; } }), 'x')",
            "'has' on proxy: trap returned falsish for property 'x' but the proxy target is not extensible",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'x', { value: 1, configurable: false }); \
             Reflect.deleteProperty(new Proxy(t, { deleteProperty: function () { return true; } }), 'x')",
            "'deleteProperty' on proxy: trap returned truish for property 'x' which is non-configurable in the proxy target",
        ),
        (
            "var t = Object.preventExtensions({ x: 1 }); \
             Reflect.deleteProperty(new Proxy(t, { deleteProperty: function () { return true; } }), 'x')",
            "'deleteProperty' on proxy: trap returned truish for property 'x' but the proxy target is non-extensible",
        ),
        (
            "Reflect.getPrototypeOf(new Proxy(Object.preventExtensions({}), { getPrototypeOf: function () { return null; } }))",
            "'getPrototypeOf' on proxy: proxy target is non-extensible but the trap did not return its actual prototype",
        ),
        (
            "Reflect.setPrototypeOf(new Proxy(Object.preventExtensions({}), { setPrototypeOf: function () { return true; } }), {})",
            "'setPrototypeOf' on proxy: trap returned truish for setting a new prototype on the non-extensible proxy target",
        ),
        (
            "Reflect.isExtensible(new Proxy({}, { isExtensible: function () { return false; } }))",
            "'isExtensible' on proxy: trap result does not reflect extensibility of proxy target (which is 'true')",
        ),
        (
            "Reflect.isExtensible(new Proxy(Object.preventExtensions({}), { isExtensible: function () { return true; } }))",
            "'isExtensible' on proxy: trap result does not reflect extensibility of proxy target (which is 'false')",
        ),
        (
            "Reflect.preventExtensions(new Proxy({}, { preventExtensions: function () { return true; } }))",
            "'preventExtensions' on proxy: trap returned truish but the proxy target is extensible",
        ),
        (
            "Reflect.getOwnPropertyDescriptor(new Proxy({}, { getOwnPropertyDescriptor: function () { return 1; } }), 'x')",
            "'getOwnPropertyDescriptor' on proxy: trap returned neither object nor undefined for property 'x'",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'x', { value: 1, configurable: false }); \
             Reflect.getOwnPropertyDescriptor(new Proxy(t, { getOwnPropertyDescriptor: function () { return undefined; } }), 'x')",
            "'getOwnPropertyDescriptor' on proxy: trap returned undefined for property 'x' which is non-configurable in the proxy target",
        ),
        (
            "var t = Object.preventExtensions({ x: 1 }); \
             Reflect.getOwnPropertyDescriptor(new Proxy(t, { getOwnPropertyDescriptor: function () { return undefined; } }), 'x')",
            "'getOwnPropertyDescriptor' on proxy: trap returned undefined for property 'x' which exists in the non-extensible proxy target",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'x', { value: 1, writable: false, configurable: false }); \
             Reflect.getOwnPropertyDescriptor(new Proxy(t, { getOwnPropertyDescriptor: function () { return { value: 2, writable: false, configurable: false }; } }), 'x')",
            "'getOwnPropertyDescriptor' on proxy: trap returned descriptor for property 'x' that is incompatible with the existing property in the proxy target",
        ),
        (
            "Reflect.getOwnPropertyDescriptor(new Proxy({}, { getOwnPropertyDescriptor: function () { return { value: 1, writable: true, configurable: false }; } }), 'x')",
            "'getOwnPropertyDescriptor' on proxy: trap reported non-configurability for property 'x' which is either non-existent or configurable in the proxy target",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'x', { value: 1, writable: true, configurable: false }); \
             Reflect.getOwnPropertyDescriptor(new Proxy(t, { getOwnPropertyDescriptor: function () { return { value: 1, writable: false, configurable: false }; } }), 'x')",
            "'getOwnPropertyDescriptor' on proxy: trap reported non-configurable and non-writable for property 'x' which is non-configurable, writable in the proxy target",
        ),
        (
            "Reflect.defineProperty(new Proxy(Object.preventExtensions({}), { defineProperty: function () { return true; } }), 'x', { value: 1, configurable: true })",
            "'defineProperty' on proxy: trap returned truish for adding property 'x'  to the non-extensible proxy target",
        ),
        (
            "Reflect.defineProperty(new Proxy({}, { defineProperty: function () { return true; } }), 'x', { value: 1, configurable: false })",
            "'defineProperty' on proxy: trap returned truish for defining non-configurable property 'x' which is either non-existent or configurable in the proxy target",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'x', { value: 1, writable: false, configurable: false }); \
             Reflect.defineProperty(new Proxy(t, { defineProperty: function () { return true; } }), 'x', { value: 2, configurable: false })",
            "'defineProperty' on proxy: trap returned truish for adding property 'x'  that is incompatible with the existing property in the proxy target",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'x', { value: 1, writable: true, configurable: false }); \
             Reflect.defineProperty(new Proxy(t, { defineProperty: function () { return true; } }), 'x', { writable: false })",
            "'defineProperty' on proxy: trap returned truish for defining non-configurable property 'x' which cannot be non-writable, unless there exists a corresponding non-configurable, non-writable own property of the target object.",
        ),
        (
            "Reflect.ownKeys(new Proxy({}, { ownKeys: function () { return 1; } }))",
            "CreateListFromArrayLike called on non-object",
        ),
        (
            "Reflect.ownKeys(new Proxy({}, { ownKeys: function () { return ['a', 'a']; } }))",
            "'ownKeys' on proxy: trap returned duplicate entries",
        ),
        (
            "var t = {}; Object.defineProperty(t, 'x', { value: 1, configurable: false }); \
             Reflect.ownKeys(new Proxy(t, { ownKeys: function () { return []; } }))",
            "'ownKeys' on proxy: trap result did not include 'x'",
        ),
        (
            "Reflect.ownKeys(new Proxy(Object.preventExtensions({}), { ownKeys: function () { return ['x']; } }))",
            "'ownKeys' on proxy: trap returned extra keys but proxy target is non-extensible",
        ),
    ];
    for (source, expected) in cases {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.message, *expected, "{source}");
    }
    assert_eq!(
        eval(
            "var t = Object.preventExtensions({}); var p = new Proxy(t, { has: function () { return true; } }); \
             [Reflect.has(p, 'missing'), 'missing' in p].join()"
        ),
        "true,true"
    );
    assert_eq!(
        eval(
            "var t = { x: 1 }; var p = new Proxy(t, { defineProperty: function () { return true; } }); \
             Reflect.defineProperty(p, 'x', { get: function () { return 1; }, configurable: true })"
        ),
        "true"
    );
}

#[test]
fn revocable_result_uses_create_data_property() {
    let source = "var setterCalls=0; \
        Object.defineProperty(Object.prototype, 'proxy', \
          { value: 'poison', writable: false, configurable: true }); \
        Object.defineProperty(Object.prototype, 'revoke', \
          { set: function () { setterCalls++; }, configurable: true }); \
        var result = Proxy.revocable({ a: 1 }, {}); \
        var proxyDesc = Object.getOwnPropertyDescriptor(result, 'proxy'); \
        var revokeDesc = Object.getOwnPropertyDescriptor(result, 'revoke'); \
        [result.proxy !== 'poison', result.proxy.a, typeof result.revoke, setterCalls, \
         proxyDesc.writable, proxyDesc.enumerable, proxyDesc.configurable, \
         revokeDesc.writable, revokeDesc.enumerable, revokeDesc.configurable].join('|')";
    assert_eq!(
        eval(source),
        "true|1|function|0|true|true|true|true|true|true"
    );
}

#[test]
fn define_property_trap_descriptor_uses_create_data_property() {
    let source = "var setterCalls=0; \
        Object.defineProperty(Object.prototype, 'writable', \
          { set: function () { setterCalls++; }, configurable: true }); \
        Object.defineProperty(Object.prototype, 'value', \
          { value: 'poison', writable: false, configurable: true }); \
        var seen; \
        var p = new Proxy({}, { defineProperty: function (t, k, d) { seen = d; return true; } }); \
        Reflect.defineProperty(p, 'x', { value: 7, writable: true, configurable: true }); \
        var d = Object.getOwnPropertyDescriptor(seen, 'value'); \
        [seen.value, seen.hasOwnProperty('value'), seen.hasOwnProperty('writable'), \
         d.writable, d.enumerable, d.configurable, setterCalls, \
         Object.getPrototypeOf(seen) === Object.prototype].join('|')";
    assert_eq!(eval(source), "7|true|true|true|true|true|0|true");
}

#[test]
fn deep_trapless_proxy_chains_do_not_overflow() {
    // The gc_zeal build collects before each proxy, so shorter chains cover the same path.
    let count = if cfg!(feature = "gc_zeal") { 200 } else { 2000 };
    let source = format!(
        "var target = {{ x: 7 }}; var getter = target; \
        for (var i = 0; i < {count}; i++) getter = new Proxy(getter, {{}}); \
        var fn = function (a) {{ return a + 1; }}; \
        for (var j = 0; j < {count}; j++) fn = new Proxy(fn, {{}}); \
        [Reflect.get(getter, 'x'), fn(41)].join('|')"
    );
    assert_eq!(eval(&source), "7|42");
}

#[test]
fn deep_proxy_handler_chains_throw_range_error() {
    // The chain must pass MAX_NATIVE_DEPTH to reach the limit, so keep more than 512 links.
    let count = if cfg!(feature = "gc_zeal") { 600 } else { 2000 };
    let source = format!(
        "var h = {{}}; for (var i = 0; i < {count}; i++) h = new Proxy({{}}, h); \
        new Proxy({{ x: 7 }}, h).x"
    );
    let error = crate::eval_fresh(&source).expect_err("handler chain");
    assert_eq!(error.kind, crate::error::ErrorKind::RangeError);
    assert_eq!(error.message, "Maximum call stack size exceeded");
}

#[test]
fn cached_proxy_traps_and_dense_array_reflect_set_follow_mutations() {
    let source = r#"
(() => {
  const out = [];
  {
    const raw = [10, 20, 30];
    const p = new Proxy(raw, {
      get(t, k, r) { return Reflect.get(t, k, r); },
      set(t, k, v, r) { return Reflect.set(t, k, v, r); },
      has(t, k) { return Reflect.has(t, k); },
      deleteProperty(t, k) { return Reflect.deleteProperty(t, k); },
      ownKeys(t) { return Reflect.ownKeys(t); },
    });
    for (let i = 0; i < 4; i++) { p.push(99); p.pop(); }
    p.push(99);
    out.push(p.join(",") + ":" + p.length);
    p.length = 2;
    out.push(p.join(",") + ":" + p.length);
    let vo = 0;
    p.length = { valueOf() { vo++; return 1; } };
    out.push(p.join(",") + ":" + vo);
    let range = "";
    try { p.length = -1; } catch (e) { range = e.name; }
    out.push(range);
  }
  {
    const target = { a: 1, b: 2 };
    const h2 = {
      get(t, k, r) { return Reflect.get(t, k, r); },
      set(t, k, v, r) { return Reflect.set(t, k, v, r); },
      has(t, k) { return Reflect.has(t, k); },
      deleteProperty(t, k) { return Reflect.deleteProperty(t, k); },
    };
    const p2 = new Proxy(target, h2);
    const warmHas = "a" in p2;
    const warmGet = p2.a;
    h2.has = () => false;
    h2.set = (t, k, v) => { t[k] = v * 10; return true; };
    h2.extra = 1;
    const afterHas = "a" in p2;
    p2.a = 3;
    const afterSet = p2.a;
    const log = [];
    Object.defineProperty(h2, "deleteProperty", {
      get() { log.push("get-del"); return () => false; },
    });
    h2.has = null;
    const fallbackHas = "a" in p2;
    const del = delete p2.b;
    h2.set = 42;
    let err = "";
    try { p2.a = 5; } catch (e) { err = e.name; }
    out.push([warmHas, warmGet, afterHas, afterSet, fallbackHas, del, err].join(":"));
    out.push(log.join(","));
  }
  return out.join("|");
})()
"#;
    assert_eq!(
        eval(source),
        "10,20,30,99:4|10,20:2|10:2|RangeError|true:1:false:30:true:false:TypeError|get-del"
    );
}

#[test]
fn proxy_dense_array_length_delete_and_reflect_set_preserve_invariants() {
    let source = r#"
(() => {
  const out = [];
  const attempt = (fn) => { try { fn(); return "ok"; } catch (e) { return e.name; } };
  out.push(attempt(() => { "length" in new Proxy([1, 2], { has: () => false }); }));
  out.push(attempt(() => {
    delete new Proxy([1, 2], { deleteProperty: () => true }).length;
  }));
  out.push(attempt(() => new Proxy(Object.freeze([1, 2]), { get: () => 3 }).length));
  out.push(attempt(() => {
    new Proxy(Object.freeze([1, 2]), { set: () => true }).length = 1;
  }));
  const roLen = [1, 2];
  Object.defineProperty(roLen, "length", { writable: false });
  out.push(attempt(() => new Proxy(roLen, { get: () => 3 }).length));
  out.push(attempt(() => {
    new Proxy(roLen, { set: () => true }).length = 1;
  }));
  const nonExt = Object.preventExtensions({ a: 1 });
  out.push(attempt(() => {
    delete new Proxy(nonExt, { deleteProperty: () => true }).a;
  }));
  const nonConf = {};
  Object.defineProperty(nonConf, "a", { value: 1, configurable: false });
  out.push(attempt(() => {
    delete new Proxy(nonConf, { deleteProperty: () => true }).a;
  }));
  const innerLog = [];
  const inner = new Proxy({ a: 1 }, {
    getOwnPropertyDescriptor(t, k) {
      innerLog.push("gopd:" + k);
      return Reflect.getOwnPropertyDescriptor(t, k);
    },
  });
  const outer = new Proxy(inner, { deleteProperty: () => true });
  delete outer.a;
  out.push(innerLog.join(","));
  const defLog = [];
  const pDef = new Proxy([1, 2], {
    set(t, k, v, r) { defLog.push("set:" + k); return Reflect.set(t, k, v, r); },
    getOwnPropertyDescriptor(t, k) {
      defLog.push("gopd:" + k);
      return Reflect.getOwnPropertyDescriptor(t, k);
    },
    defineProperty(t, k, d) {
      defLog.push("def:" + k);
      return Reflect.defineProperty(t, k, d);
    },
  });
  pDef.push(3);
  out.push(defLog.join(","));
  const protoSet = [];
  Object.defineProperty(Array.prototype, 2, {
    set(v) { protoSet.push(v); },
    configurable: true,
  });
  const p2 = new Proxy([1, 2], {
    set(t, k, v, r) { return Reflect.set(t, k, v, r); },
  });
  p2.push(7);
  out.push(protoSet.join(",") + ":" + p2.length);
  delete Array.prototype[2];
  const makeLit = () => [1, 2, 3];
  const a1 = makeLit(), a2 = makeLit();
  const pLit = new Proxy(a1, {
    set(t, k, v, r) { return Reflect.set(t, k, v, r); },
  });
  pLit.push(4);
  out.push(a1.join(",") + "/" + a2.join(","));
  return out.join("|");
})()
"#;
    assert_eq!(
        eval(source),
        concat!(
            "TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|",
            "gopd:a|set:2,gopd:2,def:2,set:length,gopd:length,def:length|7:3|",
            "1,2,3,4/1,2,3"
        )
    );
}

#[test]
fn proxied_array_methods_traps_order_and_errors() {
    let source = r#"
(() => {
  const make = (init) => {
    const ops = [];
    const raw = init.slice();
    const p = new Proxy(raw, {
      get(t, k, r) { ops.push("G:" + String(k)); return Reflect.get(t, k, r); },
      set(t, k, v, r) {
        ops.push("S:" + String(k) + "=" + v); return Reflect.set(t, k, v, r);
      },
      has(t, k) { ops.push("H:" + String(k)); return Reflect.has(t, k); },
      deleteProperty(t, k) {
        ops.push("D:" + String(k)); return Reflect.deleteProperty(t, k);
      },
    });
    return { raw, p, ops };
  };
  const name = (f) => { try { return String(f()) } catch (e) { return e.name } };
  const out = [];
  {
    const { p, ops } = make([10, 20, 30, 20]);
    out.push(p.indexOf(20) + "/" + p.lastIndexOf(20) + "/" + ops.join(","));
  }
  {
    const { p, raw, ops } = make([1, 2, 3, 4]);
    const rem = p.splice(1, 2, 9);
    out.push(rem.join(",") + "/" + raw.join(",") + "/" + ops.join(","));
  }
  {
    const { p, raw, ops } = make([2, 3]);
    out.push(p.unshift(0, 1) + "/" + raw.join(",") + "/" + ops.join(","));
  }
  {
    const { p, ops } = make([1, 2, 3]);
    out.push(p.map(x => x * 10).join(",") + "/" + ops.join(","));
  }
  {
    const { p } = make([1, 2, 3, 4]);
    out.push(p.filter(x => x % 2 === 0).join(",") + "/" +
      p.reduce((a, x) => a + x, 0));
  }
  {
    const sparse = [];
    for (let i = 0; i < 14; i++) if (i !== 5 && i !== 11) sparse[i] = i * 2;
    const p = new Proxy(sparse, {
      get: (t, k, r) => Reflect.get(t, k, r),
      set: (t, k, v, r) => Reflect.set(t, k, v, r),
      has: (t, k) => Reflect.has(t, k),
      deleteProperty: (t, k) => Reflect.deleteProperty(t, k),
    });
    out.push(p.indexOf(24) + ":" + p.lastIndexOf(20) + ":" +
      p.splice(9, 3).join(","));
  }
  {
    const p = new Proxy([5, 6, 7, 8], {});
    out.push(p.indexOf(6) + ":" + p.splice(1).join(","));
  }
  out.push(name(() => new Proxy([1, 2], { set: () => false }).push(3)));
  out.push(name(() => new Proxy([1, 2], {
    deleteProperty: () => false,
  }).pop()));
  out.push(name(() => new Proxy([1, 2], {
    has() { throw new RangeError("x"); },
  }).indexOf(1)));
  {
    const pMut = new Proxy([4, 6, 8], {
      get(t, k, r) {
        const v = Reflect.get(t, k, r);
        t = k = r = null;
        const a = [1, 2, 3];
        return v;
      },
      has(t, k) {
        t = k = null;
        const a = [1, 2, 3];
        return true;
      },
    });
    out.push(Array.prototype.indexOf.call(pMut, 6));
  }
  return out.join("|");
})()
"#;
    assert_eq!(
        eval(source),
        concat!(
            "1/3/G:indexOf,G:length,H:0,G:0,H:1,G:1,G:lastIndexOf,G:length,H:3,G:3|",
            "2,3/1,9,4/G:splice,G:length,G:constructor,H:1,G:1,H:2,G:2,H:3,G:3,",
            "S:2=4,D:3,S:1=9,S:length=3|",
            "4/0,1,2,3/G:unshift,G:length,H:1,G:1,S:3=3,H:0,G:0,S:2=2,S:0=0,",
            "S:1=1,S:length=4|",
            "10,20,30/G:map,G:length,G:constructor,H:0,G:0,H:1,G:1,H:2,G:2|",
            "2,4/10|12:10:18,20,|1:6,7,8|TypeError|TypeError|RangeError|1"
        )
    );
}

#[test]
fn callable_proxy_flags_and_deep_construct_chain() {
    let rows: &[(&str, &str)] = &[
        ("typeof new Proxy(function(){}, {})", "function"),
        ("typeof new Proxy({}, {})", "object"),
        (
            "var r = Proxy.revocable(function(){}, {}); r.revoke(); typeof r.proxy",
            "function",
        ),
        (
            "var p = function(){}; for (var i = 0; i < 200; i++) p = new Proxy(p, {}); typeof p",
            "function",
        ),
        (
            "var p = function(){}; for (var i = 0; i < 100; i++) p = new Proxy(p, {}); typeof new p()",
            "object",
        ),
        (
            "var p = function(){}; for (var i = 0; i < 5000; i++) p = new Proxy(p, {}); \
             var out; try { new p(); out = 'ok'; } catch (e) { out = e.name; } out",
            "ok",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn proxy_own_keys_and_array_like_charge_native_work() {
    let mut realm = crate::Realm::new().expect("realm");
    let mut host = crate::DefaultHost;
    let keys: String = (0..40)
        .map(|i| format!("k{i}:{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let source = format!(
        "new Proxy({{{keys}}}, {{ ownKeys: function (t) {{ return Reflect.ownKeys(t); }} }})"
    );
    let proxy = realm
        .vm
        .eval_source_named(&mut host, &source, None)
        .expect("proxy");
    let id = proxy.as_object().expect("object");
    realm.vm.reset_fuel(2);
    let error =
        super::proxy_own_keys(&mut realm.vm, &mut host, id).expect_err("ownKeys must charge fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    realm.vm.reset_fuel(u64::MAX);
    assert_eq!(
        super::proxy_own_keys(&mut realm.vm, &mut host, id)
            .expect("ownKeys")
            .len(),
        40
    );
    let array_like = realm
        .vm
        .eval_source_named(&mut host, "({ length: 1000 })", None)
        .expect("array-like");
    realm.vm.reset_fuel(1);
    let error = super::create_list_from_array_like(&mut realm.vm, &mut host, array_like, false)
        .expect_err("array-like must charge fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}

#[test]
fn fast_proxy_nested_revoked_and_deep_recursion() {
    let source = r#"
(() => {
  const log = [];
  const inner = new Proxy([7, 8], {
    get(t, k, r) { log.push("ig:" + String(k)); return Reflect.get(t, k, r); },
    has(t, k) { log.push("ih:" + String(k)); return Reflect.has(t, k); },
  });
  const outer = new Proxy(inner, {
    get(t, k, r) { log.push("og:" + String(k)); return Reflect.get(t, k, r); },
  });
  const name = (f) => { try { return String(f()) } catch (e) { return e.name } };
  const first = outer.indexOf(8);
  const order = log.join(",");
  let rev;
  rev = Proxy.revocable([1, 2], {
    get(t, k, r) { rev.revoke(); return Reflect.get(t, k, r); },
  });
  const revoked = name(() => rev.proxy.indexOf(2));
  const rec = new Proxy({ a: 1 }, { get(t, k, r) { return r[k]; } });
  const recursiveGet = name(() => rec.a);
  const recHas = new Proxy([1, 2], { has(t, k) { return k in recHas; } });
  const recursiveHas = name(() => recHas.indexOf(1));
  return [first, order, revoked, recursiveGet, recursiveHas].join("|");
})()
"#;
    assert_eq!(
        eval(source),
        concat!(
            "1|og:indexOf,ig:indexOf,og:length,ig:length,ih:0,og:0,ig:0,",
            "ih:1,og:1,ig:1|TypeError|RangeError|RangeError"
        )
    );
}

#[test]
fn proxy_traps_on_handler_prototype_cache_and_invalidate() {
    let source = "var log = []; \
        var proto = { \
            get: function (t, k) { log.push('g:' + k); return 'proto:' + k; }, \
            set: function (t, k, v) { log.push('s:' + k); t[k] = v; return true; }, \
            has: function (t, k) { log.push('h:' + k); return k === 'a'; } \
        }; \
        var handler = Object.create(proto); \
        var target = { a: 1 }; \
        var p = new Proxy(target, handler); \
        var r = []; \
        r.push(p.a, p.a, 'a' in p, p.a); \
        proto.get = function () { return 'changed'; }; \
        r.push(p.a); \
        delete proto.get; \
        r.push(p.a); \
        handler.get = function () { return 'shadow'; }; \
        r.push(p.a); \
        delete handler.get; \
        r.push(p.a); \
        proto.get = function (t, k) { return 'back:' + k; }; \
        r.push(p.a); \
        p.a = 5; \
        r.push(target.a); \
        proto.set = function (t, k, v) { t[k] = v * 2; return true; }; \
        p.a = 3; \
        r.push(target.a); \
        proto.has = function () { return false; }; \
        r.push('a' in p); \
        Object.setPrototypeOf(handler, { \
            get: function (t, k) { return 'replaced:' + k; }, \
            has: function () { return true; } \
        }); \
        r.push(p.a, 'a' in p, target.a, log.join(',')); \
        r.join('|')";
    assert_eq!(
        eval(source),
        "proto:a|proto:a|true|proto:a|changed|1|shadow|1|back:a|5|6|false|replaced:a|true|6|g:a,g:a,h:a,g:a,s:a"
    );
}

#[test]
fn proxy_trap_cache_preserves_revoked_invariants_and_nested_proxies() {
    let source = "var attempt = function (fn) { \
            try { return 'ok:' + fn(); } catch (e) { return e.name + ':' + e.message; } }; \
        var t = {}; \
        Object.defineProperty(t, 'x', { value: 1, writable: false, configurable: false }); \
        var handler = Object.create({ \
            get: function () { return 2; }, \
            set: function () { return true; }, \
            has: function () { return false; } \
        }); \
        var p = new Proxy(t, handler); \
        var get1 = attempt(function () { return Reflect.get(p, 'x'); }); \
        var get2 = attempt(function () { return Reflect.get(p, 'x'); }); \
        var set1 = attempt(function () { return Reflect.set(p, 'x', 2); }); \
        var set2 = attempt(function () { return Reflect.set(p, 'x', 2); }); \
        var has1 = attempt(function () { return Reflect.has(p, 'x'); }); \
        var has2 = attempt(function () { return Reflect.has(p, 'x'); }); \
        var rev = Proxy.revocable({ y: 1 }, Object.create({ get: function () { return 2; } })); \
        var before = rev.proxy.y; \
        rev.revoke(); \
        var revGet = attempt(function () { return rev.proxy.y; }); \
        var revSet = attempt(function () { rev.proxy.y = 2; return true; }); \
        var revHas = attempt(function () { return 'y' in rev.proxy; }); \
        var inner = new Proxy({ z: 1 }, Object.create({ \
            get: function (t, k) { return 'inner:' + k; } \
        })); \
        var outer = new Proxy(inner, Object.create({ \
            get: function (t, k) { return t[k]; } \
        })); \
        var nested = [outer.z, outer.z, Reflect.get(outer, 'z')].join(','); \
        [get1, get2, set1, set2, has1, has2, before, revGet, revSet, revHas, nested].join('|')";
    assert_eq!(
        eval(source),
        concat!(
            "TypeError:'get' on proxy: property 'x' is a read-only and non-configurable data ",
            "property on the proxy target but the proxy did not return its actual value ",
            "(expected '1' but got '2')|",
            "TypeError:'get' on proxy: property 'x' is a read-only and non-configurable data ",
            "property on the proxy target but the proxy did not return its actual value ",
            "(expected '1' but got '2')|",
            "TypeError:'set' on proxy: trap returned truish for property 'x' which exists in ",
            "the proxy target as a non-configurable and non-writable data property with a ",
            "different value|",
            "TypeError:'set' on proxy: trap returned truish for property 'x' which exists in ",
            "the proxy target as a non-configurable and non-writable data property with a ",
            "different value|",
            "TypeError:'has' on proxy: trap returned falsish for property 'x' which exists in ",
            "the proxy target as non-configurable|",
            "TypeError:'has' on proxy: trap returned falsish for property 'x' which exists in ",
            "the proxy target as non-configurable|",
            "2|TypeError:Cannot perform operation on a revoked proxy|",
            "TypeError:Cannot perform operation on a revoked proxy|",
            "TypeError:Cannot perform operation on a revoked proxy|inner:z,inner:z,inner:z"
        )
    );
}

#[test]
fn deep_proxy_trap_chains_throw_range_error_across_all_traps() {
    let source = r#"
(() => {
  const depth = 600;
  const wrap = (handler) => {
    let p = {};
    for (let i = 0; i < depth; i++) p = new Proxy(p, handler);
    return p;
  };
  const attempt = (fn) => {
    try { fn(); return "ok"; } catch (e) { return e.name; }
  };
  const out = [
    attempt(() => Object.getPrototypeOf(wrap({
      getPrototypeOf(t) { return Object.getPrototypeOf(t); },
    }))),
    attempt(() => Object.setPrototypeOf(wrap({
      setPrototypeOf(t, p) { return Reflect.setPrototypeOf(t, p); },
    }), null)),
    attempt(() => Object.isExtensible(wrap({
      isExtensible(t) { return Reflect.isExtensible(t); },
    }))),
    attempt(() => Object.preventExtensions(wrap({
      preventExtensions(t) { return Reflect.preventExtensions(t); },
    }))),
    attempt(() => Object.getOwnPropertyDescriptor(wrap({
      getOwnPropertyDescriptor(t, k) { return Reflect.getOwnPropertyDescriptor(t, k); },
    }), "a")),
    attempt(() => Object.defineProperty(wrap({
      defineProperty(t, k, d) { return Reflect.defineProperty(t, k, d); },
    }), "a", { value: 1 })),
    attempt(() => Reflect.ownKeys(wrap({
      ownKeys(t) { return Reflect.ownKeys(t); },
    }))),
  ];
  let empty = { k: 7 };
  for (let i = 0; i < 2000; i++) empty = new Proxy(empty, {});
  out.push(String(Object.isExtensible(empty)));
  out.push(Reflect.ownKeys(empty).join(","));
  let shallow = { x: 1 };
  for (let i = 0; i < 4; i++) {
    shallow = new Proxy(shallow, { isExtensible(t) { return Reflect.isExtensible(t); } });
  }
  out.push(String(Object.isExtensible(shallow)));
  return out.join("|");
})()
"#;
    assert_eq!(
        eval(source),
        "RangeError|RangeError|RangeError|RangeError|RangeError|RangeError|RangeError|true|k|true"
    );
}

#[test]
fn array_like_lazy_growth_handles_nested_large_lengths_without_oom() {
    let source = r#"
(() => {
  let depth = 0;
  const bad = {
    length: 1000000,
    get 0() {
      depth++;
      if (depth < 24) {
        return Reflect.apply(() => 0, null, bad);
      }
      throw new RangeError("stopped");
    },
  };
  try {
    Reflect.apply(() => 0, null, bad);
    return "no";
  } catch (e) {
    return e.name + ":" + e.message + ":" + depth;
  }
})()
"#;
    assert_eq!(eval(source), "RangeError:stopped:24");
}

#[test]
fn revoke_proxy_clears_target_and_ignores_non_proxy_objects() {
    let mut realm = crate::Realm::new().expect("realm");
    let mut host = crate::DefaultHost;
    let rev = realm
        .vm
        .eval_source_named(&mut host, "Proxy.revocable({ secret: 1 }, {})", None)
        .expect("revocable");
    let proxy_atom = realm.vm.atoms.intern("proxy");
    let revoke_atom = realm.vm.atoms.intern("revoke");
    let proxy = crate::vm::get_property(&mut realm.vm, &mut host, rev, proxy_atom).expect("proxy");
    let revoke =
        crate::vm::get_property(&mut realm.vm, &mut host, rev, revoke_atom).expect("revoke");
    let proxy_id = proxy.as_object().expect("proxy id");
    let raw = super::proxy_data_id(realm.vm.heap.header(proxy_id)).expect("proxy slot");
    let before = *realm.vm.heap.proxies.get_raw(raw).expect("before");
    assert!(!before.revoked && before.target.is_object() && before.handler.is_object());
    realm
        .vm
        .call_value(revoke, crate::value::Value::UNDEFINED, &[], &mut host)
        .expect("revoke");
    let after = *realm.vm.heap.proxies.get_raw(raw).expect("after");
    assert!(after.revoked);
    assert!(after.target.is_null());
    assert!(after.handler.is_null());
    let plain = realm
        .vm
        .eval_source_named(&mut host, "({ a: 1 })", None)
        .expect("plain");
    let native_atom = realm.vm.atoms.intern("__ks_proxy_revoke_native");
    let native = realm.vm.hidden_global(native_atom).expect("revoke native");
    realm
        .vm
        .call_value(native, crate::value::Value::UNDEFINED, &[plain], &mut host)
        .expect("non-proxy revoke must not touch proxy arena");
}

#[test]
fn proxy_own_keys_duplicate_key_still_throws_type_error() {
    let error = crate::eval_fresh(
        "Reflect.ownKeys(new Proxy({}, { ownKeys: function () { return ['a', 'a']; } }))",
    )
    .expect_err("duplicate ownKeys");
    assert_eq!(error.kind, crate::error::ErrorKind::TypeError);
}

fn full_gc(
    vm: &mut crate::vm::Vm,
    host: &mut dyn crate::host::HostHooks<crate::vm::Vm>,
    _this: crate::value::Value,
    _args: &[crate::value::Value],
) -> Result<crate::value::Value, crate::error::JsError> {
    vm.collect_garbage(host);
    Ok(crate::value::Value::UNDEFINED)
}

const REUSE: &str = "function reuse() {
    full();
    const junk = [];
    for (let i = 0; i < 64; i++) junk.push({ junk: i }, () => i, [i]);
    return junk.length;
}";

fn gc_engine() -> crate::Engine {
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("full");
    let full = vm.register_native(atom, full_gc as crate::vm::NativeFnPtr);
    vm.declare_global(atom, full, true);
    engine
        .eval_script(&format!("{REUSE}; 0"))
        .expect("reuse helper");
    engine
}

fn assert_kept(name: &str, source: &str, expected: &str) {
    let mut engine = gc_engine();
    let wrapped = format!("(() => {{ try {{ {source} }} catch (e) {{ return 'threw ' + e }} }})()");
    assert_eq!(
        engine.eval_script(&wrapped).expect("eval"),
        expected,
        "{name}"
    );
}

#[test]
fn reflect_define_property_keeps_a_fresh_descriptor_value_while_the_trap_getter_runs() {
    // reflect_method roots desc fields before proxy_define_own_property, so this covers the
    // trap path; the unrooted splice path is covered in ops_tests.
    let source = r#"
        let leaked;
        const proxy = new Proxy({}, {
            get defineProperty() {
                reuse();
                return (t, k, d) => { leaked = d.value; return true; };
            },
        });
        const desc = { get value() { return "kept_" + "x".repeat(8); } };
        Reflect.defineProperty(proxy, "a", desc);
        return String(leaked);
    "#;
    assert_kept("reflect defineProperty", source, "kept_xxxxxxxx");
}

#[test]
fn nested_proxy_descriptors_keep_target_values_across_is_extensible() {
    // The inner trap returns a fresh string held only by the nested guard's popped frame.
    let source = r#"
        const target = {};
        Object.defineProperty(target, "a", {
            value: "secret_" + "x".repeat(64), writable: false, configurable: false,
        });
        const inner = new Proxy(target, {
            getOwnPropertyDescriptor() {
                return { value: "secret_" + "x".repeat(64), writable: false, configurable: false };
            },
            isExtensible() {
                full();
                const junk = [];
                for (let i = 0; i < 512; i++) junk.push("y".repeat(70) + (i % 10));
                return true;
            },
        });
        const outerGet = new Proxy(inner, {
            getOwnPropertyDescriptor() {
                return { value: "secret_" + "x".repeat(64), writable: false, configurable: false };
            },
        });
        const desc = Object.getOwnPropertyDescriptor(outerGet, "a");
        return desc ? String(desc.value) : "none";
    "#;
    assert_kept(
        "nested proxy descriptors",
        source,
        &format!("secret_{}", "x".repeat(64)),
    );
}

#[test]
fn proxy_set_prototype_of_keeps_proto_across_the_trap_getter() {
    // The proto is allocated in Rust with no root; the trap getter's reuse() sweeps it.
    let mut engine = gc_engine();
    let setup = "globalThis.proxy = new Proxy({}, {
            get setPrototypeOf() {
                reuse();
                return (t, p) => { globalThis.seen = p; return true; };
            },
        });
        0";
    engine.eval_script(setup).expect("setup");
    {
        let host = &mut crate::DefaultHost;
        let vm = &mut engine.realm_mut().vm;
        let proxy = vm
            .eval_source_named(&mut *host, "proxy", None)
            .expect("proxy");
        let proxy_id = proxy.as_object().expect("proxy id");
        let proto =
            vm.alloc_plain_object(crate::heap::SlabClass::Class1, crate::value::ShapeId::EMPTY);
        let proto_id = proto.as_object().expect("proto id");
        let atom = vm.intern("tag");
        let value = crate::builtins::sval(vm, "proto");
        crate::builtins::object::define_data(
            vm,
            proto_id,
            atom,
            value,
            crate::shape::PropertyFlags::DEFAULT,
        )
        .expect("define tag");
        let result = crate::builtins::object::set_proto(vm, &mut *host, proxy_id, Some(proto_id))
            .expect("set proto");
        assert!(result);
    }
    assert_eq!(
        engine.eval_script("seen && seen.tag").expect("seen"),
        "proto"
    );
}

#[test]
fn deep_trapped_proxy_internal_methods_throw_range_error() {
    let count = if cfg!(feature = "gc_zeal") { 600 } else { 2000 };
    let source = r#"
(() => {
  const hit = (fn) => { try { fn(); return "ok"; } catch (e) { return e.name + ":" + e.message; } };
  const wrap = (t, h) => { let p = t; for (let i = 0; i < COUNT; i++) p = new Proxy(p, h); return p; };
  const pIsExt = wrap({}, { isExtensible() { return true; } });
  const pGpo = wrap(Object.preventExtensions({}), {
    getPrototypeOf() { return Object.prototype; },
  });
  const pSetProto = wrap(Object.preventExtensions({}), {
    setPrototypeOf() { return true; },
    getPrototypeOf() { return Object.prototype; },
  });
  const pPrevExt = wrap(Object.preventExtensions({}), {
    preventExtensions() { return true; },
    isExtensible() { return false; },
  });
  const pGopd = wrap({}, { getOwnPropertyDescriptor() { return undefined; } });
  const pDefProp = wrap({}, {
    defineProperty() { return true; },
    getOwnPropertyDescriptor() { return undefined; },
  });
  const pOwnKeys = wrap({}, { ownKeys() { return []; } });
  const pFnGpo = wrap(Object.preventExtensions(function () {}), {
    getPrototypeOf() { return Function.prototype; },
  });
  const pFnGopd = wrap(function () {}, { getOwnPropertyDescriptor() { return undefined; } });
  const cases = [
    () => Object.isExtensible(pIsExt),
    () => Object.getPrototypeOf(pGpo),
    () => Reflect.setPrototypeOf(pSetProto, Object.prototype),
    () => Object.preventExtensions(pPrevExt),
    () => Object.getOwnPropertyDescriptor(pGopd, "a"),
    () => Object.defineProperty(pDefProp, "a", { value: 1 }),
    () => Reflect.ownKeys(pOwnKeys),
    () => new Proxy(pGopd, { get() { return 1; } }).a,
    () => { new Proxy(pGopd, { set() { return true; } }).a = 1; },
    () => { pGopd.a = 1; },
    () => "a" in new Proxy(pGopd, { has() { return false; } }),
    () => delete new Proxy(pGopd, { deleteProperty() { return true; } }).a,
    () => Object.prototype.toString.call(new Proxy(pGopd, { get() { return "Tag"; } })),
    () => pGpo instanceof Object,
    () => Function.prototype.bind.call(pFnGpo),
    () => Function.prototype.bind.call(pFnGopd),
    () => JSON.stringify(pOwnKeys),
  ];
  return cases.map(hit).join("|");
})()
"#
    .replace("COUNT", &count.to_string());
    let expected = vec!["RangeError:Maximum call stack size exceeded"; 17].join("|");
    assert_eq!(eval(&source), expected);
}

#[test]
fn deep_proxy_stack_overflow_recovers_engine() {
    let mut engine = crate::Engine::new().expect("engine");
    let count = if cfg!(feature = "gc_zeal") { 600 } else { 2000 };
    let source = format!(
        "var p = {{}}; for (var i = 0; i < {count}; i++) p = new Proxy(p, {{ isExtensible() {{ return true; }} }}); \
         Object.isExtensible(p)"
    );
    let error = engine.eval_script(&source).expect_err("deep chain");
    assert_eq!(error.kind, crate::error::ErrorKind::RangeError);
    assert_eq!(error.message, "Maximum call stack size exceeded");
    assert_eq!(engine.eval_script("1 + 1").expect("recovers"), "2");
}

#[test]
fn shallow_trapped_and_deep_trapless_proxy_meta_ops_succeed() {
    let deep = if cfg!(feature = "gc_zeal") { 200 } else { 2000 };
    let source = r#"
(() => {
  const out = [];
  const wrap = (t, h, n) => { let p = t; for (let i = 0; i < n; i++) p = new Proxy(p, h); return p; };
  const shallow = (t, h) => wrap(t, h, 5);
  out.push(Reflect.isExtensible(shallow({}, { isExtensible() { return true; } })));
  out.push(Reflect.getPrototypeOf(shallow({}, {
    getPrototypeOf() { return Object.prototype; },
  })) === Object.prototype);
  out.push(Reflect.setPrototypeOf(shallow({}, {
    setPrototypeOf() { return true; },
  }), Object.prototype));
  out.push(Reflect.preventExtensions(shallow(Object.preventExtensions({}), {
    preventExtensions() { return true; },
    isExtensible() { return false; },
  })));
  out.push(String(Reflect.getOwnPropertyDescriptor(shallow({}, {
    getOwnPropertyDescriptor() { return undefined; },
  }), "a")));
  out.push(Reflect.defineProperty(shallow({}, {
    defineProperty() { return true; },
  }), "a", { value: 1 }));
  out.push(Reflect.ownKeys(shallow({}, { ownKeys() { return []; } })).length);
  out.push(Object.prototype.toString.call(shallow({}, {})));
  out.push(shallow({}, {}) instanceof Object);
  out.push(Function.prototype.bind.call(shallow(function () { return 42; }, {}))());
  out.push(JSON.stringify(shallow({}, {})));
  const obj = wrap({}, {}, DEEP);
  out.push(Object.getPrototypeOf(obj) === Object.prototype);
  out.push(Object.isExtensible(obj));
  out.push(String(Object.getOwnPropertyDescriptor(obj, "a")));
  out.push(Reflect.ownKeys(obj).length);
  out.push(Object.defineProperty(obj, "a", { value: 1 }) === obj);
  out.push(Object.setPrototypeOf(obj, Object.prototype) === obj);
  out.push(Object.preventExtensions(obj) === obj && Object.isExtensible(obj) === false);
  out.push(Object.prototype.toString.call(obj));
  out.push(obj instanceof Object);
  const fn = wrap(function () { return 42; }, {}, DEEP);
  out.push(Function.prototype.bind.call(fn)());
  out.push(JSON.stringify(wrap({}, {}, DEEP)));
  return out.join("|");
})()
"#
    .replace("DEEP", &deep.to_string());
    assert_eq!(
        eval(&source),
        concat!(
            "true|true|true|true|undefined|true|0|[object Object]|true|42|{}|",
            "true|true|undefined|0|true|true|true|[object Object]|true|42|{}"
        )
    );
}

#[test]
fn same_value_agrees_with_code_units_across_encodings_and_primitives() {
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let ascii = vm.heap.strings.intern_latin1(b"xxabcyy");
    let latin = vm.heap.strings.intern_latin1(b"\xC3\xA9t\xE9");
    let wide = vm
        .heap
        .strings
        .intern_utf16(&[0x61, 0x62, 0x63, 0x0394, 0xD83D, 0xDE00]);
    let narrow_as_wide = vm.heap.strings.intern_utf16(&[0x61, 0x62, 0x63]);
    let high_surrogate = vm.heap.strings.intern_utf16(&[0xD800]);
    let low_surrogate = vm.heap.strings.intern_utf16(&[0xDC00]);
    let abc = vm.heap.strings.slice(ascii, 2, 3);
    let wide_abc = vm.heap.strings.slice(wide, 0, 3);
    let single = vm.heap.strings.slice(ascii, 2, 1);
    let empty_slice = vm.heap.strings.slice(ascii, 0, 0);
    let rope = vm.heap.strings.rope(abc, latin);
    let same_rope = vm.heap.strings.rope(wide_abc, latin);
    let repeat_rope = vm.heap.strings.rope(abc, abc);
    let flat_abcabc = vm.heap.strings.intern_latin1(b"abcabc");
    let mixed_src =
        "a".repeat(6000) + "\u{00E9}" + &"b".repeat(4000) + "\u{20AC}" + &"c".repeat(4000);
    let wide_owned = vm.heap.alloc_string(mixed_src.clone());
    let wide_borrowed = vm.heap.alloc_str(&mixed_src);
    let samples = [
        crate::value::StringId::EMPTY,
        empty_slice,
        crate::value::StringId(1 + 97),
        single,
        ascii,
        latin,
        wide,
        narrow_as_wide,
        high_surrogate,
        low_surrogate,
        abc,
        wide_abc,
        rope,
        same_rope,
        repeat_rope,
        flat_abcabc,
        wide_owned,
        wide_borrowed,
    ];
    for &a in &samples {
        for &b in &samples {
            let expected = vm.heap.strings.code_units(a) == vm.heap.strings.code_units(b);
            let actual = super::same_value(
                vm,
                crate::value::Value::from_string(a),
                crate::value::Value::from_string(b),
            );
            assert_eq!(actual, expected, "{a:?} vs {b:?}");
        }
    }
    let nan = crate::value::Value::from_f64(f64::NAN);
    let pos_zero = crate::value::Value::from_f64(0.0);
    let neg_zero = crate::value::Value::from_f64(-0.0);
    let int_zero = crate::value::Value::from_i32(0);
    assert!(super::same_value(vm, nan, nan));
    assert!(!super::same_value(vm, pos_zero, neg_zero));
    assert!(!super::same_value(vm, neg_zero, pos_zero));
    assert!(super::same_value(vm, pos_zero, int_zero));
    assert!(super::same_value(vm, int_zero, pos_zero));
    assert!(!super::same_value(vm, neg_zero, int_zero));
    assert!(!super::same_value(vm, int_zero, neg_zero));
    assert!(super::same_value(vm, neg_zero, neg_zero));
    let b1 = crate::value::Value::from_bigint(vm.heap.alloc_bigint(crate::bigint::BigInt::from(7)));
    let b2 = crate::value::Value::from_bigint(vm.heap.alloc_bigint(crate::bigint::BigInt::from(7)));
    let b3 = crate::value::Value::from_bigint(vm.heap.alloc_bigint(crate::bigint::BigInt::from(8)));
    assert!(super::same_value(vm, b1, b1));
    assert!(super::same_value(vm, b1, b2));
    assert!(!super::same_value(vm, b1, b3));
    assert!(!super::same_value(
        vm,
        crate::value::Value::from_string(crate::value::StringId::EMPTY),
        crate::value::Value::FALSE,
    ));
    assert!(!super::same_value(
        vm,
        crate::value::Value::NULL,
        crate::value::Value::UNDEFINED,
    ));
}

#[test]
fn object_is_and_proxy_invariants_match_same_value_across_string_encodings() {
    let source = r#"
(() => {
  const out = [];
  const join = (a, b) => a + b;
  const ropeAscii = join("ab", "cd");
  const sliceAscii = "xxabcdyy".slice(2, 6);
  const latin1 = "\u00e9t\u00e9";
  const latin1Rope = join("\u00e9", "t\u00e9");
  const wideFromUtf16 = "\u00e9t\u00e9\u20ac".slice(0, 3);
  const emoji = "\uD83D\uDE00";
  const emojiRope = join("\uD83D", "\uDE00");
  const loneHigh = "\uD800";
  const loneLow = "\uDC00";
  const sameObj = {};
  out.push(
    Object.is(NaN, NaN),
    Object.is(0 / 0, Number("x")),
    Object.is(0, -0),
    Object.is(-0, 0),
    Object.is(-0, -0),
    Object.is(0, +0),
    Object.is(ropeAscii, "abcd"),
    Object.is(ropeAscii, sliceAscii),
    Object.is(sliceAscii, "abce"),
    Object.is("a", "xa".slice(1, 2)),
    Object.is("", "x".slice(1)),
    Object.is(latin1, latin1Rope),
    Object.is(latin1, wideFromUtf16),
    Object.is(latin1Rope, wideFromUtf16),
    Object.is(wideFromUtf16, "ete"),
    Object.is(emoji, emojiRope),
    Object.is(loneHigh, "\uD800"),
    Object.is(loneHigh, loneLow),
    Object.is(10n, 5n + 5n),
    Object.is(10n, 11n),
    Object.is(sameObj, sameObj),
    Object.is(sameObj, {}),
    Object.is("0", 0),
    Object.is(null, undefined),
    Object.is(),
    Object.is(undefined),
    Object.is(1),
    Object.is(1, 1, 2),
  );
  let hot = 0;
  for (let i = 0; i < 32; i++) {
    if (Object.is(i, i)) hot++;
  }
  out.push(hot);
  const target = {};
  Object.defineProperty(target, "s", {
    value: latin1,
    writable: false,
    configurable: false,
  });
  const okProxy = new Proxy(target, { get: () => wideFromUtf16 });
  out.push(okProxy.s === latin1);
  const badProxy = new Proxy(target, { get: () => "other" });
  let err = "none";
  try { badProxy.s; } catch (e) { err = e.name; }
  out.push(err);
  const okDef = Reflect.defineProperty(
    new Proxy(target, { defineProperty: () => true }),
    "s",
    { value: wideFromUtf16, writable: false, configurable: false },
  );
  out.push(okDef);
  let defErr = "none";
  try {
    Reflect.defineProperty(
      new Proxy(target, { defineProperty: () => true }),
      "s",
      { value: "other", writable: false, configurable: false },
    );
  } catch (e) {
    defErr = e.name;
  }
  out.push(defErr);
  return out.join(",");
})()
"#;
    assert_eq!(
        eval(source),
        concat!(
            "true,true,false,false,true,true,",
            "true,true,false,true,true,true,true,true,false,",
            "true,true,false,true,false,true,false,false,false,",
            "true,true,false,true,32,true,TypeError,true,TypeError"
        )
    );
}
