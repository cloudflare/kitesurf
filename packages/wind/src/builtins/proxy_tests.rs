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
fn same_value_compares_strings_by_text_and_handles_ieee_numbers() {
    let source = r#"(() => {
        const dynamic = () => 'a' + 'bc';
        return [
            Object.is(dynamic(), 'abc'),
            Object.is('abc', 'abd'),
            Object.is(-0, +0),
            Object.is(-0, -0),
            Object.is(NaN, NaN),
            Object.is(0, 0.0),
            Object.is('a', ['a'].join('')),
        ].join();
    })()"#;
    assert_eq!(eval(source), "true,false,false,true,true,true,true");
}

#[test]
fn proxy_own_keys_checks_duplicates_before_missing_and_extras() {
    let rows: &[(&str, &str)] = &[
        (
            "(() => { try { Reflect.ownKeys(new Proxy({}, { ownKeys: () => ['a', ['a'].join('')] })); return 'ok'; } catch (e) { return e.name + ': ' + e.message; } })()",
            "TypeError: 'ownKeys' on proxy: trap returned duplicate entries",
        ),
        (
            "(() => { const t = Object.defineProperty({}, 'x', { value: 1, configurable: false }); try { Reflect.ownKeys(new Proxy(t, { ownKeys: () => ['x', 'x'] })); return 'ok'; } catch (e) { return e.name + ': ' + e.message; } })()",
            "TypeError: 'ownKeys' on proxy: trap returned duplicate entries",
        ),
        (
            "(() => { const t = Object.defineProperty({}, 'x', { value: 1, configurable: false }); return Reflect.ownKeys(new Proxy(t, { ownKeys: () => ['y', 'x', 'z'] })).join(); })()",
            "y,x,z",
        ),
        (
            "(() => { const t = Object.preventExtensions({ x: 1 }); try { Reflect.ownKeys(new Proxy(t, { ownKeys: () => [] })); return 'ok'; } catch (e) { return e.name + ': ' + e.message; } })()",
            "TypeError: 'ownKeys' on proxy: trap result did not include 'x'",
        ),
        (
            "Reflect.ownKeys(new Proxy(Object.preventExtensions({ b: 2, a: 1 }), { ownKeys: () => ['b', 'a'] })).join()",
            "b,a",
        ),
        (
            "(() => { const s = Symbol('s'), t = { [s]: 1 }; Object.preventExtensions(t); return Reflect.ownKeys(new Proxy(t, { ownKeys: () => [s] }))[0] === s; })()",
            "true",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
#[ignore]
fn bench_proxy_symbol_barriers() {
    let source = r#"(() => {
        const strings = [];
        for (let i = 0; i < 64; i++) strings.push('s' + i);
        let same = 0;
        for (let i = 0; i < 20000; i++) {
            const a = strings[i & 63], b = 's' + (i & 63);
            if (Object.is(a, b)) same++;
        }
        for (let i = 0; i < 200; i++) Symbol.for('key' + i);
        for (let i = 0; i < 10000; i++) {
            const key = 'key' + (i % 200);
            if (Symbol.keyFor(Symbol.for(key)) === key) same++;
        }
        const target = {};
        for (let i = 0; i < 100; i++) target['p' + i] = i;
        const keys = Object.keys(target);
        const proxy = new Proxy(target, { ownKeys: () => keys });
        for (let i = 0; i < 5000; i++) if (Reflect.ownKeys(proxy).length === 100) same++;
        const arr = [];
        for (let i = 0; i < 100; i++) arr.push(i);
        let sum = 0;
        for (let i = 0; i < 10000; i++) {
            for (const v of arr) sum += v;
            arr[i % 100] = i;
        }
        return same + (sum > 0 ? 1 : 0);
    })()"#;
    let mut engine = crate::Engine::new().expect("engine");
    let start = std::time::Instant::now();
    let checksum = engine.eval_script(source).expect("bench");
    let millis = start.elapsed().as_secs_f64() * 1000.0;
    assert!(!checksum.is_empty());
    println!("bench_proxy_symbol_barriers: {millis:.2} ms");
}
