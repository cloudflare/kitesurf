// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
    realm.vm.fuel = 2;
    let error =
        super::proxy_own_keys(&mut realm.vm, &mut host, id).expect_err("ownKeys must charge fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    realm.vm.fuel = u64::MAX;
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
    realm.vm.fuel = 1;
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

// Traps that run from Rust have to match the specification behavior in every case.

use crate::Engine;
use crate::counters::{Event, total};

/// Runs a function body that returns true. It gets a function that turns errors into their name,
/// because most of the cases here compare several of them.
fn check(source: &str) {
    const NAMES: &str = "const name = (f) => {
        try { return String(f()) } catch (e) { return e.name } };";
    let source = format!("(() => {{ {NAMES} {source} }})()");
    let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, "true", "{source}");
}

/// Only the script that calls `f` may start a loop of its own. Everything it calls has to run
/// in that one.
fn check_single_loop(setup: &str, expected: &str) {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(setup).expect(setup);
    let before = total(Event::NestedRun);
    assert_eq!(engine.eval_script("f(50)").expect(setup), expected);
    assert_eq!(total(Event::NestedRun) - before, 1, "{setup}");
}

#[test]
fn traps_run_in_the_same_loop() {
    check_single_loop(
        "const p = new Proxy({ a: 1 }, {
             get: (t, k) => t[k],
             set(t, k, v) { t[k] = v; return true },
             has: (t, k) => k in t });
         function f(n) { let s = 0; for (let i = 0; i < n; i++) {
             p.a = i; p['b'] = 1; p[3] = 2;
             s += p.a + p['b'] + p[3] + ('a' in p) + ('z' in p) } return s }",
        "1425",
    );
    check_single_loop(
        "class H {
             get(t, k, r) { return Reflect.get(t, k, r) }
             set(t, k, v, r) { return Reflect.set(t, k, v, r) }
             has(t, k) { return Reflect.has(t, k) } }
         const p = new Proxy({ a: 1 }, new H), q = new Proxy([5], new H);
         function f(n) { let s = 0; for (let i = 0; i < n; i++) {
             p.a = i; s += p.a + q[0] + q.length + ('a' in p) } return s }",
        "1575",
    );
    check_single_loop(
        "const add = (a, b) => a + b, plain = new Proxy(add, {});
         const p = new Proxy(add, { apply: (t, self, args) => t(...args) * 2 }), o = { p, plain };
         function f(n) { let s = 0; for (let i = 0; i < n; i++)
             s += p(i, 1) + plain(i, 1) + o.p(1, 1) + o.plain.call(null, 1, 1); return s }",
        "4125",
    );
    check_single_loop(
        "const p = new Proxy({ a: 1 }, { set: null });
         function f(n) { let s = 0; for (let i = 0; i < n; i++)
             s += p.a + ('a' in p) + ('b' in p); return s }",
        "100",
    );
}

/// Numeric code computes an index in the instruction that uses it. Such an instruction is longer
/// than others, and the trap has to return behind it.
#[test]
fn elements_with_a_computed_index_run_their_traps_in_the_same_loop() {
    check_single_loop(
        "const t = { sum: 0 };
         const p = new Proxy(t, { get: (t, k) => +k, set(t, k, v) { t.sum += v; return true } });
         function f(n) { let s = 0, j = 0; for (let i = 0; i < n; i++) {
             s += p[i + 1]; p[j++] = i; p[i - 1] = 1 } return s + t.sum + j }",
        "2600",
    );
    check(
        "const log = [], p = new Proxy([1, 2.5, 3], {
             get(t, k) { log.push(k); return t[k] },
             set(t, k, v) { log.push(k + '=' + v); t[k] = v; return true } });
         let i = 0; const r = [p[i + 1], p[i++], p[i] | 0, p[--i] | 0, i];
         p[i++] = 7; p[i + 1] = 8; p[i] |= 0; p[i--] += 1; r.push(i);
         return r.join() === '2.5,1,2,1,0,0' && log.join() === '1,0,1,0,0=7,2=8,1,1=2,1,1=3'",
    );
}

const ELEMENT_FORMS: &str = "[...[]]; (() => {
    const id = (x) => x, bad = []; let log = [];
    const show = (v) => typeof v + ' ' + String(v), note = (...all) => { log.push(all.map(show).join(' ')) };
    const list = () => [3.5, '7', , 5, null], accessor = (k) => ({
        get() { note('get', k); return k + 0.5 }, set(v) { note('set', k, v) } });
    const makers = [
        () => new Proxy(list(), {
            get(t, k) { note('get', k); return t[k] },
            set(t, k, v) { note('set', k, v); t[k] = v; return true },
            has(t, k) { note('has', k); return k in t } }),
        () => new Proxy(list(), {
            get(t, k) { note('get', k); t = k = 0; const a = 1, b = 2, c = 3; return a + b + c + 0.5 },
            set(t, k, v) { note('set', k, v); t = k = v = null; const a = 1, b = 2, c = 3; return a + b + c } }),
        () => new Proxy({}, {
            get(t, k) { note('get', k); if (k == 1) throw new RangeError(k);
                return { valueOf() { note('value'); return 4.5 } } },
            set(t, k, v) { note('set', k, v); if (k == 1) throw new RangeError(k); return k > 1 } }),
        () => new Proxy(list(), {}),
        () => Object.create(new Proxy({}, {
            get(t, k) { note('get', k); return k }, set(t, k, v) { note('set', k, v); return true } })),
        () => new Proxy(Object.freeze([1, 2]), { get: () => 2, set: () => true, has: () => false }),
        () => Object.defineProperties({}, { 0: accessor(0), 1: accessor(1), 2: accessor(2), 3: accessor(3) }),
        () => new Int8Array([3, -4, 5]), () => new Float64Array([1.5, -2.5, 3]),
        () => new Uint32Array(4).fill(-1), () => new Proxy(new Int16Array([6, 7]), { get: (t, k) => t[k] }),
        list, () => 'text', () => null];
    const run = (f, make, i) => {
        log = []; let end;
        try { end = f(make(), i, 9).map(show).join() } catch (e) { end = e.name }
        return log.join() + ' -> ' + end };
    for (const [form, fused, single] of [FORMS]) for (const at in makers) for (const i of [VALUES]) {
        const [x, y] = [run(fused, makers[at], i), run(single, makers[at], i)];
        if (x !== y) bad.push([form, at, show(i), x, y].join(' : ')) }
    return bad.slice(0, 5).join(' | ') })()";

/// A call around the index keeps the instruction for it apart. Both ways have to do the same in
/// the same order, for every kind of object that runs code or converts what it stores.
#[test]
fn elements_with_a_computed_index_agree_with_single_steps() {
    const KEYS: [&str; 10] = [
        "i + 1",
        "i++",
        "i",
        "i - 1",
        "i >> 1",
        "(i + 1) >> 1",
        "i | 0",
        "++i",
        "--i",
        "i--",
    ];
    const USES: [&str; 8] = [
        "o[KEY]",
        "ID(o[KEY]) | 0",
        "o[KEY] = v",
        "o[KEY] |= 0",
        "o[KEY] += v",
        "o[KEY]++",
        "--o[KEY]",
        "(KEY) in o",
    ];
    // Zeal collects before every allocation and is too slow for all of them.
    // The first two keys have an offset and a step, and numbers and text take turns below.
    let zeal = cfg!(feature = "gc_zeal");
    let (keys, values) = if zeal {
        (&KEYS[..2], "1")
    } else {
        let values = "0, 1, 2, -1, 1.5, '1', 2147483647, null, 1n, { valueOf: () => 1 }";
        (&KEYS[..], values)
    };
    let function = |form: &str| {
        format!("(o, i, v) => {{ const old = [i, v], r = {form}; return [r, i, v, ...old] }}")
    };
    for (at, form) in USES.into_iter().enumerate() {
        let values = if zeal && at % 2 == 1 { "'1'" } else { values };
        let forms: Vec<String> = keys
            .iter()
            .map(|key| {
                let fused = form.replace("KEY", key).replace("ID", "");
                let single = form
                    .replace("KEY", &format!("id({key})"))
                    .replace("ID", "id");
                format!("['{fused}', {}, {}]", function(&fused), function(&single))
            })
            .collect();
        let source = ELEMENT_FORMS
            .replace("[FORMS]", &format!("[{}]", forms.join(", ")))
            .replace("[VALUES]", &format!("[{values}]"));
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, "", "{form}");
    }
}

#[test]
fn traps_get_their_arguments() {
    for source in [
        "const log = [], t = {}, h = {
             get() { log.push(this === h, arguments.length, arguments[0] === t, arguments[1],
                 arguments[2] === p); return 7 },
             set() { log.push(this === h, arguments.length, arguments[1], arguments[2],
                 arguments[3] === p); return 1 },
             has() { log.push(this === h, arguments.length, arguments[1]); return 1 } };
         const p = new Proxy(t, h), r = [p.a, p.b = 3, 'c' in p];
         return r.join() === '7,3,true'
             && log.join() === 'true,3,true,a,true,true,4,b,3,true,true,2,c'",
        "const s = Symbol('s'), keys = [], note = (t, k) => keys.push(typeof k + ':' + String(k));
         const p = new Proxy({}, { get: note, set: note, has: note });
         p[1]; p[-1]; p[1.5]; p['x']; p[s]; p[{ toString: () => 'o' }]; p[null];
         p[2] = 0; p[s] = 0; 3 in p; s in p;
         return keys.join() === 'string:1,string:-1,string:1.5,string:x,symbol:Symbol(s),string:o,'
             + 'string:null,string:2,symbol:Symbol(s),string:3,symbol:Symbol(s)'",
        "const t = function (a) { return a }, h = { apply(target, self, args) {
             return [this === h, target === t, self === o, Array.isArray(args), args].join() } };
         const o = { m: new Proxy(t, h) };
         return o.m(1, 2, 3) === 'true,true,true,true,1,2,3' && o.m() === 'true,true,true,true,'",
        "const t = { v: 2, m(a) { return this === p ? a * this.v : 'other' } }, log = [];
         const p = new Proxy(t, { get(t, k) { log.push(k); return t[k] } }), plain = new Proxy(t, {});
         return p.m(3) === 6 && p.m(4) === 8 && plain.m(3) === 'other' && log.join() === 'm,v,m,v'
             && name(() => p.missing()) === 'TypeError' && name(() => plain.missing()) === 'TypeError'",
        "const p = new Proxy(function () { 'use strict'; return this }, {}), o = { p };
         return p() === undefined && o.p() === o && p.call(5) === 5",
        "const p = new Proxy({ v: 1 }, { get(target, key, self) {
             target = null; key = 'other'; self = 0;
             const a = 1, b = 2, c = 3; return a + b + c } });
         const f = (x, y) => { const before = x + y;
             return [before, p.v, before * p.v, Math.max(x, p.v, y)].join() };
         return f(1, 2) === '3,6,18,6'",
        "const child = Object.create(new Proxy({}, {
             get: (t, k, r) => r === child ? k : 'other', has: () => true }));
         return child.x === 'x' && 'y' in child",
    ] {
        check(source);
    }
}

#[test]
fn answers_are_checked_against_the_target() {
    for source in [
        "const fixed = Object.defineProperty({ free: 1 }, 'a', { value: 1 });
         const p = new Proxy(fixed, { get: () => 2 }), read = () => name(() => p.a);
         return p.free === 2 && read() === 'TypeError' && read() === 'TypeError'",
        "const p = new Proxy({ a: 1 }, { answer: 1, get(t, k) {
             Object.defineProperty(t, k, { value: 1, writable: false, configurable: false });
             return this.answer } });
         const q = new Proxy({ a: 1 }, { get(t) { Object.freeze(t); return 2 } });
         return p.a === 1 && name(() => q.a) === 'TypeError'",
        "const t = Object.defineProperties({}, {
             n: { value: NaN }, z: { value: -0 }, s: { value: 'ab' } });
         const p = new Proxy(t, { get: (t, k) => k === 's' ? 'a' + 'b' : k === 'n' ? NaN : 0 });
         return Number.isNaN(p.n) && p.s === 'ab' && name(() => p.z) === 'TypeError'",
        "const t = Object.freeze([1, 2]);
         const p = new Proxy(t, { get: (t, k) => k === 'length' ? t.length : 5 });
         return name(() => p[0]) === 'TypeError' && p.length === 2 && p[7] === 5",
        "const p = new Proxy(function f() {}, { get: () => 1 });
         return p.prototype === 1 && p.name === 1",
        "const t = Object.defineProperty({ a: 1 }, 'fixed', { value: 1 }), r = [];
         const no = new Proxy(t, { has: () => false }), yes = new Proxy(t, { has: () => 'yes' });
         r.push(name(() => 'a' in no), name(() => 'fixed' in no), name(() => 'b' in yes));
         Object.preventExtensions(t);
         r.push(name(() => 'a' in no), name(() => 'b' in no));
         r.push(name(() => 'b' in yes), name(() => 'a' in yes));
         return r.join() === 'false,TypeError,true,TypeError,false,true,true'",
        "const t = Object.defineProperty({}, 'a', { value: 1 });
         Object.defineProperty(t, 'g', { get: () => 1 });
         const write = (p, k, v) => name(() => { p[k] = v; return 'ok' });
         const yes = new Proxy(t, { set: () => true }), no = new Proxy(t, { set: () => 0 });
         return [write(yes, 'a', 1), write(yes, 'a', 2), write(yes, 'g', 1), write(yes, 'b', 1),
             write(no, 'a', 2)].join() === 'ok,TypeError,TypeError,ok,ok'",
    ] {
        check(source);
    }
}

/// The assignment decides whether a refusal is an error, not the trap. So the two differ in
/// their strictness here.
#[test]
fn a_refused_assignment_is_an_error_in_strict_code_only() {
    let source = "var no = new Proxy({}, { set: () => { 'use strict'; return false } }), r = [];
        var loose = new Proxy({}, { set: () => false });
        no.a = 1; no['b'] = 1; no[0] = 1;
        (function () { 'use strict';
            const all = [
                () => { loose.a = 1 }, () => { loose['b' + 1] = 1 }, () => { loose[0] = 1 }];
            for (const f of all)
                try { f(); r.push('ok') } catch (e) { r.push(e.name + ': ' + e.message) } })();
        r.join()";
    let message = "TypeError: 'set' on proxy: trap returned falsish for property";
    let expected = ["a", "b1", "0"].map(|key| format!("{message} '{key}'"));
    let result = crate::eval_fresh(source).expect("assignments");
    assert_eq!(result, expected.join(","));
}

#[test]
fn traps_can_throw_return_late_and_go_deep() {
    for source in [
        "const p = new Proxy({}, { get(t, k) { if (k === 'bad') throw k; return k } }), seen = [];
         for (const k of ['a', 'bad', 'b'])
             try { seen.push(p[k]) } catch (e) { seen.push('caught ' + e) }
             finally { seen.push('f') }
         return seen.join() === 'a,f,caught bad,f,b,f'",
        "const p = new Proxy({ a: 1 }, { get(t, k) {
             try { return t[k] } finally { t.done = (t.done ?? 0) + 1 } } });
         return p.a === 1 && p.a === 1 && p.done === 2",
        "const p = new Proxy(Object.freeze({ a: 1 }), { get(t, k) {
             try { return { fresh: 1 } } finally { ({}) } } });
         return name(() => p.a) === 'TypeError'",
        "const p = new Proxy({}, { get: (t, k, r) => r[k] });
         return name(() => p.a) === 'RangeError'",
        "const fs = [], p = new Proxy({}, { get(t, k) {
             let n = 0; fs.push(() => ++n + k); return n } });
         p.a; p.b; fs[0](); return fs[0]() === '2a' && fs[1]() === '1b'",
        "const p = new Proxy({ a: 1 }, { get: (t, k) => t[k] });
         function* g() { for (let i = 0; i < 3; i++) yield p.a + i }
         return [...g()].join() === '1,2,3'",
        "const inner = new Proxy({ a: 1 }, { get: (t, k) => t[k] + 1 });
         return new Proxy(inner, { get: (t, k) => t[k] * 10 }).a === 20",
    ] {
        check(source);
    }
}

/// The caller owns the registers for the check only while the trap runs, however it ends. If they
/// stayed, a loop would need more of them in every step.
#[test]
fn traps_leave_the_registers_of_their_caller_as_they_were() {
    // The errors alone take three allocations in every round, and zeal collects before each.
    // The limit leaves room for what a call adds to the registers at once.
    let rounds = if cfg!(feature = "gc_zeal") { 300 } else { 2000 };
    let mut engine = Engine::new().expect("engine");
    let source = "(() => {
        const refuse = () => { throw 'refused' };
        const p = new Proxy({}, { get: (t, k) => k === 'bad' ? refuse() : k, set: () => true, has: () => true });
        const fixed = new Proxy(Object.freeze({ a: 1 }), { get: () => 2 });
        let caught = 0;
        for (let i = 0; i < ROUNDS; i++) {
            p.a = p.b; 'c' in p;
            try { p.bad } catch { caught++ }
            try { fixed.a } catch { caught++ }
        }
        return caught })()";
    let source = source.replace("ROUNDS", &rounds.to_string());
    let caught = engine.eval_script(&source).expect("loop");
    assert_eq!(caught, (2 * rounds).to_string());
    assert!(engine.realm().vm.regs.len() < 1000 + rounds);
}

/// Each call needs an array for its arguments. Collecting before every one of them, with that many
/// frames to visit, would take minutes.
#[test]
fn apply_traps_that_call_each_other_forever_end_in_an_error() {
    if cfg!(feature = "gc_zeal") {
        return;
    }
    check(
        "const p = new Proxy(function () {}, { apply: (t, self, args) => p(...args) });
         return name(() => p(1)) === 'RangeError'",
    );
}

#[test]
fn unusual_handlers_and_traps_keep_the_general_path() {
    for source in [
        "const read = (h, t = { a: 1 }) => name(() => new Proxy(t, h).a);
         return [read({ get: 1 }), read({ get: null }), read({ get get() { return () => 3 } }),
             read(new Proxy({}, { get: () => () => 4 })), read({ get: class {} }),
             read({ get: function () { return this.v }.bind({ v: 5 }) }),
             read({ get: Reflect.get }), read({ get: new Proxy(() => 6, {}) }),
             read({}, new Proxy({ a: 7 }, {})),
             read({ get: () => 8 }, new Uint8Array(1)), read({ get: function* () {} }),
             read(Object.create({ get: () => 9 }))].join()
             === 'TypeError,1,3,4,TypeError,5,1,6,7,8,[object Generator],9'",
        "const { proxy, revoke } = Proxy.revocable({ a: 1 }, {
             get(t, k) { revoke(); return t[k] } });
         return proxy.a === 1 && name(() => proxy.a) === 'TypeError'
             && name(() => { proxy.a = 1 }) === 'TypeError'
             && name(() => 'a' in proxy) === 'TypeError'",
        "const { proxy, revoke } = Proxy.revocable(() => 1, {}), r = [name(proxy)]; revoke();
         r.push(name(proxy), name(new Proxy({}, { apply: () => 1 })), name(new Proxy(class {}, {})),
             name(new Proxy(class {}, { apply: () => 2 })), name(new Proxy(() => 1, { apply: 1 })),
             name(new Proxy(() => 1, { get apply() { return () => 3 } })),
             name(new Proxy(() => 1, { apply: Reflect.apply })), name(new Proxy(Math.abs, {})));
         return r.join() === '1,TypeError,TypeError,TypeError,2,TypeError,3,1,NaN'",
        "class A { #v = 1; static read(o) { return o.#v } }
         const p = new Proxy(new A, { get: () => 5 });
         return name(() => A.read(p)) === 'TypeError' && p.v === 5",
        "const p = new Proxy({}, { get: (t, k) => k });
         return new Function('p', 'with (p) { return typeof x }')(p) === 'undefined'",
    ] {
        check(source);
    }
}

/// `Reflect.set` with a proxy as receiver asks that proxy for the property and then defines it.
/// Only traps can notice, so without them the target is written directly.
#[test]
fn reflect_set_through_a_proxy_still_follows_the_specification() {
    for source in [
        "const log = [], h = { set: (t, k, v, r) => Reflect.set(t, k, v, r) };
         const t = { a: 1 }, p = new Proxy(t, h); p.a = 2; p.b = 3;
         const before = JSON.stringify(t);
         h.defineProperty = (t, k, d) => {
             log.push(k + JSON.stringify(d)); return Reflect.defineProperty(t, k, d) };
         p.a = 4; p.c = 5; delete h.defineProperty;
         h.getOwnPropertyDescriptor = (t, k) => {
             log.push(k); return Reflect.getOwnPropertyDescriptor(t, k) };
         p.a = 6;
         return before === '{\"a\":2,\"b\":3}' && JSON.stringify(t) === '{\"a\":6,\"b\":3,\"c\":5}'
             && log.join('|') === 'a{\"value\":4}|c{\"value\":5,\"writable\":true,'
                 + '\"enumerable\":true,\"configurable\":true}|a'",
        "const r = []; let self = null;
         for (const t of [Object.freeze({ a: 1 }), Object.create({ set a(v) { self = this } }),
             Object.create(Object.freeze({ a: 1 })), [1], Object.preventExtensions({})]) {
             const p = new Proxy(t, { set: Reflect.set });
             p.a = 5; r.push(Object.hasOwn(t, 'a') + ':' + (self === p)); self = null }
         return r.join() === 'true:false,false:true,false:false,true:false,false:false'",
        "const a = {}, b = { x: 1 }, p = new Proxy(a, {});
         return Reflect.set(b, 'x', 2, p) && a.x === 2 && b.x === 1",
        "const t = { a: 1 }, p = new Proxy(t, {}); p.a = 2; p.b = 3; p[0] = 4;
         return Object.keys(t).join() === '0,a,b' && t.a === 2 && t[0] === 4",
    ] {
        check(source);
    }
}

#[test]
fn cached_handler_and_array_targets_follow_mutations() {
    for source in [
        "const log = [];
         class H {
             get(t, k, r) { log.push('get ' + String(k)); return Reflect.get(t, k, r) }
             set(t, k, v, r) { log.push('set ' + String(k)); return Reflect.set(t, k, v, r) }
             has(t, k) { log.push('has ' + String(k)); return Reflect.has(t, k) }
         }
         const target = { a: 1 }, handler = new H(), p = new Proxy(target, handler);
         let sum = 0;
         for (let i = 0; i < 3; i++) {
             sum += p.a;
             if (i === 0) H.prototype.get = function (t, k) { log.push('new get ' + String(k)); return 10 };
         }
         Reflect.set(target, 'a', 2, p);
         const beforeDefine = log.length;
         H.prototype.defineProperty = function (t, k, d) {
             log.push('define ' + String(k)); return Reflect.defineProperty(t, k, d) };
         const defined = Reflect.set(target, 'a', 3, p);
         const afterDefine = log.length;
         delete H.prototype.defineProperty;
         const plain = Reflect.set(target, 'a', 4, p);
         return sum === 21 && target.a === 4 && defined && plain && afterDefine === beforeDefine + 1
             && log[0] === 'get a' && log[1] === 'new get a' && log[2] === 'new get a'
             && log[beforeDefine] === 'define a'",
        "const arr = [1, 2], log = [];
         const p = new Proxy(arr, {
             get(t, k, r) { log.push('get ' + String(k)); return Reflect.get(t, k, r) },
             set(t, k, v, r) { log.push('set ' + String(k)); return Reflect.set(t, k, v, r) },
             has(t, k) { log.push('has ' + String(k)); return Reflect.has(t, k) } });
         const read = p[0] + p[1] + p.length;
         p[0] = 5;
         const updated = arr[0] === 5 && p[0] === 5 && ('1' in p) && !('5' in p);
         const holes = [1, , 3];
         Array.prototype[1] = 'proto';
         const hp = new Proxy(holes, {
             get(t, k, r) { return Reflect.get(t, k, r) },
             has(t, k) { return Reflect.has(t, k) } });
         const inherited = hp[1] === 'proto' && ('1' in hp);
         delete Array.prototype[1];
         return read === 5 && updated && inherited && log.includes('get 0') && log.includes('set 0')
             && log.includes('has 1')",
        "const arr = [1, 2];
         const p = new Proxy(arr, {
             get: (t, k) => k === 'length' ? t.length : 5,
             set: () => true,
             has: () => false });
         Object.freeze(arr);
         const frozenChecks = name(() => p[0]) === 'TypeError'
             && name(() => { p[0] = 7 }) === 'TypeError'
             && name(() => '0' in p) === 'TypeError'
             && p.length === 2;
         const fixed = [1, 2];
         Object.defineProperty(fixed, 0, { configurable: false, writable: false, value: 9 });
         const q = new Proxy(fixed, { get: () => 5, set: () => true, has: () => false });
         const fixedChecks = name(() => q[0]) === 'TypeError'
             && name(() => { q[0] = 7 }) === 'TypeError'
             && name(() => '0' in q) === 'TypeError'
             && fixed[0] === 9 && q[1] === 5;
         return frozenChecks && fixedChecks",
        "const pass = new Proxy(Object.create({ a: undefined }), {});
         return ('a' in pass) === true && ('b' in pass) === false && pass.a === undefined
             && Reflect.has(pass, 'a') === true && Reflect.has(pass, 'b') === false
             && Reflect.get(pass, 'a') === undefined && Reflect.get(pass, 'missing') === undefined",
        "const plain = new Proxy({}, { get() { try { return 'a' } finally {} } });
         const replaced = new Proxy({}, { get() { try { return 'a' } finally { return 'b' } } });
         return plain.x === 'a' && replaced.x === 'b'",
        "const seen = [];
         const p = new Proxy({ a: 1 }, {
             get(t, k) { seen.push(arguments.length, arguments[1]); return t[k] },
             set(t, k, v) { seen.push(arguments.length, arguments[1]); t[k] = v; return true },
             has(t, k) { seen.push(arguments.length, arguments[1]); return k in t } });
         const read = p.a;
         p.b = 2;
         const present = 'a' in p, calls = seen.join();
         return read === 1 && present && p.b === 2 && calls === '3,a,4,b,2,a'",
        "const loose = new Proxy({}, { set: () => false });
         const strict = new Proxy({}, { set: () => false });
         loose.a = 1;
         let message = '';
         try { (function () { 'use strict'; strict.a = 1 })() } catch (e) { message = e.message }
         return Object.hasOwn(loose, 'a') === false && message.includes('trap returned falsish for property')
             && message.includes(\"'a'\")",
    ] {
        check(source);
    }
    check_single_loop(
        "const fin = new Proxy({}, { get() { try { return 1 } finally { return 2 } } });
         const args = new Proxy({ a: 3 }, { get(t, k) { return arguments.length === 3 ? t[k] : 0 } });
         const loose = new Proxy({}, { set: () => false });
         const strict = new Proxy({}, { set: () => false });
         function f(n) { let sum = 0, caught = 0;
             for (let i = 0; i < n; i++) {
                 sum += fin.x + args.a;
                 loose.a = i;
                 try { (function () { 'use strict'; strict.a = i })() } catch (e) { caught++ }
             }
             return sum + ':' + caught }",
        "250:50",
    );
}

/// Cached `handler.get` slots must observe in-place writes, deletion, prototype fallback,
/// accessor redefinition, non-callable traps, revocation, and `Reflect.get` calls.
#[test]
fn cached_get_trap_follows_handler_mutations_and_revocation() {
    check(
        "const t = { a: 1, b: 2 };
         const h = { get: (o, k) => o[k] * 10 };
         const p = new Proxy(t, h);
         const r1 = p.a + p.a;
         h.get = (o, k) => o[k] * 100;
         const r2 = p.a;
         h.get = undefined;
         const r3 = p.a;
         h.get = (o, k) => o[k] + 5;
         const r4 = p.a;
         Object.setPrototypeOf(h, { get: (o, k) => o[k] + 50 });
         const r5 = p.a;
         delete h.get;
         const r6 = p.a;
         let gCalls = 0;
         Object.defineProperty(h, 'get', {
             configurable: true,
             get() { gCalls++; return (o, k) => o[k] + 7; },
         });
         const r7 = p.a;
         Object.defineProperty(h, 'get', { configurable: true, value: 42 });
         const r8 = name(() => p.a);
         const rev = Proxy.revocable({ a: 1 }, { get: (o, k) => o[k] + 1 });
         const r9 = rev.proxy.a;
         rev.revoke();
         const r10 = name(() => rev.proxy.a);
         const rh = { get: (o, k) => o[k] + 3 };
         const rp = new Proxy({ a: 1 }, rh);
         const r11 = Reflect.get(rp, 'a');
         rh.get = (o, k) => o[k] + 4;
         const r12 = Reflect.get(rp, 'a');
         rh.get = null;
         const r13 = Reflect.get(rp, 'a');
         rh.get = 9;
         const r14 = name(() => Reflect.get(rp, 'a'));
         return r1 === 20 && r2 === 100 && r3 === 1 && r4 === 6 && r5 === 6 && r6 === 51
             && r7 === 8 && gCalls === 1 && r8 === 'TypeError' && r9 === 2
             && r10 === 'TypeError' && r11 === 4 && r12 === 5 && r13 === 1
             && r14 === 'TypeError'",
    );
}

/// Targets whose shape tracks `all_configurable` stay in one loop, while fixed properties,
/// frozen targets, and targets mutated during the trap still enforce `get` invariants.
#[test]
fn all_configurable_target_invariants_enforced_before_and_during_trap() {
    check_single_loop(
        "const t = { a: 1, b: 2 };
         const p = new Proxy(t, { get: (o, k) => o[k] + 1 });
         function f(n) { let s = 0; for (let i = 0; i < n; i++) s += p.a + p.b; return s }",
        "250",
    );
    check(
        "const t1 = { a: 1 };
         Object.defineProperty(t1, 'x', { value: 10, writable: false, configurable: false });
         const p1 = new Proxy(t1, { get: (o, k) => k === 'a' ? 99 : 20 });
         const t2 = { a: 1 };
         Object.defineProperty(t2, 'y', { set() {}, configurable: false });
         const p2 = new Proxy(t2, { get: () => 5 });
         const t3 = { a: 1 };
         const p3 = new Proxy(t3, {
             get(o, k) {
                 Object.defineProperty(o, k, { value: 1, writable: false, configurable: false });
                 return 2;
             },
         });
         const t4 = { a: 1 };
         const p4 = new Proxy(t4, { get(o) { Object.freeze(o); return 2; } });
         const p5 = new Proxy(Object.freeze({ a: 1 }), { get: () => 2 });
         const p6 = new Proxy(Object.seal({ a: 1 }), { get: () => 2 });
         const p7 = new Proxy(Object.freeze({ a: 1 }), { get: () => 1 });
         return p1.a === 99 && name(() => p1.x) === 'TypeError'
             && p2.a === 5 && name(() => p2.y) === 'TypeError'
             && name(() => p3.a) === 'TypeError' && name(() => p4.a) === 'TypeError'
             && name(() => p5.a) === 'TypeError' && p6.a === 2 && p7.a === 1",
    );
}

#[test]
fn proxy_set_in_loop_and_defines_on_cache_invalidation() {
    check_single_loop(
        r#"const t = { count: 0 };
        const p = new Proxy(t, {
          get: (o, k, r) => Reflect.get(o, k, r),
          set: (o, k, v, r) => Reflect.set(o, k, v, r),
        });
        function f(n) {
          "use strict";
          let s = 0;
          for (let i = 0; i < n; i++) { p.count = i; s += p.count; }
          return s;
        }"#,
        "1225",
    );
    check(
        r#"
        const pFalse = new Proxy({ x: 1 }, { set() { return false; } });
        const rStrict = name(() => { "use strict"; pFalse.x = 2; });
        const rSloppy = (() => { return (pFalse.x = 2); })();
        const tRo = {};
        Object.defineProperty(tRo, "a", {
          value: 10, writable: false, configurable: false,
        });
        const pRo = new Proxy(tRo, { set: () => true });
        const rRoDiff = name(() => { pRo.a = 99; });
        const rRoSame = name(() => { pRo.a = 10; return "ok"; });
        const tNoSet = {};
        Object.defineProperty(tNoSet, "a", { get() { return 1; }, configurable: false });
        const pNoSet = new Proxy(tNoSet, { set: () => true });
        const rNoSet = name(() => { pNoSet.a = 2; });
        const midT = { a: 1 };
        const pMid = new Proxy(midT, { set(o, k, v) { Object.freeze(o); return true; } });
        const rMid = name(() => { pMid.a = 5; });
        const log = [];
        const t1 = { a: 0 };
        const h1 = { set(o, k, v, r) { return Reflect.set(o, k, v, r); } };
        const p1 = new Proxy(t1, h1);
        for (let i = 0; i < 4; i++) p1.a = i;
        h1.defineProperty = (o, k, d) => {
          log.push("d1:" + k + "=" + d.value);
          return Reflect.defineProperty(o, k, d);
        };
        p1.a = 10;
        h1.getOwnPropertyDescriptor = (o, k) => {
          log.push("g1:" + k);
          return Reflect.getOwnPropertyDescriptor(o, k);
        };
        p1.a = 11;
        const t2 = { a: 0 };
        const h2 = {
          set(o, k, v, r) { return Reflect.set(o, k, v, r); },
          defineProperty: undefined,
        };
        const p2 = new Proxy(t2, h2);
        for (let i = 0; i < 4; i++) p2.a = i;
        h2.defineProperty = (o, k, d) => {
          log.push("d2:" + k + "=" + d.value);
          return Reflect.defineProperty(o, k, d);
        };
        p2.a = 20;
        const t3 = { a: 0 };
        const h3 = { set(o, k, v, r) { return Reflect.set(o, k, v, r); } };
        const p3 = new Proxy(t3, h3);
        for (let i = 0; i < 4; i++) p3.a = i;
        Object.setPrototypeOf(h3, {
          defineProperty(o, k, d) {
            log.push("d3:" + k);
            return Reflect.defineProperty(o, k, d);
          },
        });
        p3.a = 30;
        const t4 = { a: 0 };
        const h4 = { set(o, k, v, r) { return Reflect.set(o, k, v, r); } };
        const p4 = new Proxy(t4, h4);
        for (let i = 0; i < 4; i++) p4.a = i;
        Object.prototype.defineProperty = function (o, k, d) {
          log.push("d4:" + k);
          return Reflect.defineProperty(o, k, d);
        };
        try { p4.a = 40; } finally { delete Object.prototype.defineProperty; }
        const rev = Proxy.revocable({ a: 0 }, {
          set(o, k, v, r) { return Reflect.set(o, k, v, r); },
        });
        for (let i = 0; i < 4; i++) rev.proxy.a = i;
        rev.revoke();
        const rRev = name(() => { rev.proxy.a = 1; });
        const got = [rStrict, rSloppy, rRoDiff, rRoSame, rNoSet, rMid, rRev,
          log.join("|"), t1.a, t2.a, t3.a, t4.a].join(",");
        return got === "TypeError,2,TypeError,ok,TypeError,TypeError,TypeError," +
          "d1:a=10|g1:a|d1:a=11|d2:a=20|d3:a|d4:a,11,20,30,40";
        "#,
    );
}

#[test]
fn symbol_tagged_array_proxy_invariants_and_key_cache() {
    check_single_loop(
        r#"const sym = Symbol("adm");
        const a = [10, 20];
        a[sym] = 1;
        const p = new Proxy(a, {
          get: (o, k, r) => Reflect.get(o, k, r),
          set: (o, k, v, r) => Reflect.set(o, k, v, r),
        });
        function f(n) {
          let s = 0;
          for (let i = 0; i < n; i++) {
            p[0] = i; p[sym] = i + 1; s += p[0] + p[sym] + p.length;
          }
          return s;
        }"#,
        "2600",
    );
    check(
        r#"
        const sym = Symbol("adm");
        const a2 = [1, 2, 3];
        a2[sym] = 7;
        const pLie = new Proxy(a2, {
          get: () => 99, set: () => true, has: () => false,
          deleteProperty: () => true,
        });
        const a3 = [1, 2];
        a3[sym] = 1;
        Object.defineProperty(a3, 0, {
          value: 1, writable: false, configurable: false,
        });
        const pNc = new Proxy(a3, {
          get: () => 99, set: () => true, has: () => false,
          deleteProperty: () => true,
        });
        const a4 = [1, 2];
        a4[sym] = 1;
        Object.defineProperty(a4, "length", { writable: false });
        const pRoLen = new Proxy(a4, { get: () => 99, set: () => true });
        const got = [
          pLie.length, pLie[sym],
          name(() => { pLie.length = 3; return "ok"; }),
          name(() => "length" in pLie), name(() => 0 in pLie),
          name(() => delete pLie.length), name(() => delete pLie[0]),
          name(() => pNc[0]), name(() => { pNc[0] = 9; }),
          name(() => 0 in pNc), name(() => delete pNc[0]),
          name(() => pRoLen.length),
          name(() => { pRoLen.length = 5; }),
        ].join(",");
        return got === "99,99,ok,TypeError,false,TypeError,true,TypeError," +
          "TypeError,TypeError,TypeError,TypeError,TypeError";
        "#,
    );
}

#[test]
fn key_cache_reads_dynamic_keys_after_collection() {
    let mut engine = Engine::new().expect("engine");
    let first = engine
        .eval_script(
            r#"var seen = [];
            var p = new Proxy({}, { get(t, k) { seen.push(k); return k; } });
            for (let i = 0; i < 20; i++) p["k" + i];
            seen.join(",")"#,
        )
        .expect("warm keys");
    let churn = if cfg!(feature = "gc_zeal") { 50 } else { 2000 };
    engine
        .eval_script(&format!(
            r#"seen.length = 0;
            var junk = [];
            for (let i = 0; i < {churn}; i++) junk.push("dead" + i + "-" + (i * 7));
            junk = null; 0"#
        ))
        .expect("churn");
    let mut host = crate::DefaultHost;
    engine.realm_mut().vm.collect_garbage(&mut host);
    engine
        .eval_script(&format!(
            r#"var junk2 = [];
            for (let i = 0; i < {churn}; i++) junk2.push("x" + i);
            for (let i = 0; i < 20; i++) p["k" + i];
            seen.join(",")"#
        ))
        .expect("rebuilt keys");
    let second = engine.eval_script("seen.join(',')").expect("read keys");
    let expected: Vec<String> = (0..20).map(|i| format!("k{i}")).collect();
    assert_eq!(first, expected.join(","));
    assert_eq!(second, first);
}
