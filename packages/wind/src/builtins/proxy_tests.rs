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

