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
