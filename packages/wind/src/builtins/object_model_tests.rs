// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Property lookup, key order and prototype changes, with answers taken from V8.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::realm::Realm;
use crate::vm::ops;

fn run(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("eval failed: {error}\n{source}"))
}

#[test]
fn reflect_get_typed_array_length_honours_receiver_and_prototype() {
    let rows = [
        (
            "Reflect.get(new Uint8Array(2), 'length', new Uint8Array(5))",
            "5",
        ),
        (
            "(function(){ try { Reflect.get(new Uint8Array(2), 'length', {}) } catch (e) { return e.name } })()",
            "TypeError",
        ),
        (
            "Object.defineProperty(Uint8Array.prototype, 'length', { value: 99, configurable: true }); \
             try { [Reflect.get(new Uint8Array(2), 'length'), \
                    Reflect.get(new Proxy(new Uint8Array(2), {}), 'length')].join() } \
             finally { delete Uint8Array.prototype.length }",
            "99,99",
        ),
        (
            "Reflect.get(new Proxy(new Uint8Array(2), {}), 'length', new Uint8Array(5))",
            "5",
        ),
        (
            "(function(){ try { Reflect.get(new Proxy(new Uint8Array(2), {}), 'length', {}) } catch (e) { return e.name } })()",
            "TypeError",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), expected, "{source}");
    }
}

#[test]
fn own_enumerable_keys_keeps_insertion_order_for_recreated_function_meta() {
    let mut realm = Realm::new().expect("realm");
    let mut host = crate::DefaultHost;
    let value = realm
        .vm
        .eval_source(
            "(function(){ function f() {} delete f.length; delete f.name; f.a = 1; \
             Object.defineProperty(f, 'length', { value: 7, enumerable: true, configurable: true }); \
             Object.defineProperty(f, 'name', { value: 'g', enumerable: true, configurable: true }); \
             return f })()",
            &mut host,
        )
        .expect("eval");
    let keys = super::own_enumerable_keys(&mut realm.vm, &mut host, value).expect("keys");
    let mut names = Vec::new();
    for key in keys {
        let text = ops::to_string_value_with_host(&mut realm.vm, &mut host, key).expect("string");
        let id = text.as_string().expect("string value");
        names.push(realm.vm.heap.strings.to_rust_string_lossy(id));
    }
    assert_eq!(names.join(","), "a,length,name");
}

#[cfg(feature = "local-math-cold")]
#[test]
fn object_model_matches_v8_for_recently_unified_paths() {
    let rows = [
        (
            "var o = { a: 1 }; o[2] = 'b'; o[1] = 'a'; JSON.stringify(o)",
            r#"{"1":"a","2":"b","a":1}"#,
        ),
        (
            "(function(){ 'use strict'; return Reflect.deleteProperty(new Uint8Array(2), '0') })()",
            "false",
        ),
        (
            "String(Reflect.getOwnPropertyDescriptor(Proxy, 'prototype'))",
            "undefined",
        ),
        (
            "delete Map.prototype.get.name; \
             [Object.getOwnPropertyDescriptor(Map.prototype.get, 'name') === undefined, \
              Reflect.get(Map.prototype.get, 'name') === ''].join()",
            "true,true",
        ),
        ("Object.is(Math.sin(0), 0)", "true"),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), expected, "{source}");
    }
}

#[test]
fn prototype_changes_invalidate_warm_caches() {
    let rows: &[(&str, &str)] = &[
        (
            "var oldP = { x: 'old' }, newP = { x: 'new' }, o = Object.create(oldP); \
             function read() { return o.x } \
             for (var i = 0; i < 300; i++) read(); \
             Object.setPrototypeOf(o, newP); \
             var first = read(); \
             for (var i = 0; i < 300; i++) read(); \
             Object.setPrototypeOf(o, oldP); [first, read()].join()",
            "new,old",
        ),
        (
            "var empty = {}, full = { z: 3 }, o = Object.create(empty); \
             function read() { return o.z } \
             for (var i = 0; i < 300; i++) read(); \
             Object.setPrototypeOf(o, full); var added = read(); \
             for (var i = 0; i < 300; i++) read(); \
             Object.setPrototypeOf(o, empty); [added, String(read())].join()",
            "3,undefined",
        ),
        (
            "var a = { v: 'a' }, b = { v: 'b' }; \
             var top = Object.create(a), mid = Object.create(top), o = Object.create(mid); \
             function readMid() { return o.v } \
             for (var i = 0; i < 300; i++) readMid(); \
             Object.setPrototypeOf(mid, b); var afterMid = readMid(); \
             for (var i = 0; i < 300; i++) readMid(); \
             var top2 = Object.create(a), child = Object.create(top2); \
             function readTop() { return child.v } \
             for (var i = 0; i < 300; i++) readTop(); \
             Object.setPrototypeOf(top2, b); [afterMid, readMid(), readTop()].join()",
            "b,b,b",
        ),
        (
            "var a = { v: 'a' }, b = { v: 'b' }; var o = Object.create(a); \
             function read(x) { return x.v } \
             for (var i = 0; i < 300; i++) read(o); \
             Object.setPrototypeOf(o, b); var child = Object.create(o), last = ''; \
             for (var i = 0; i < 300; i++) last = read(child); last",
            "b",
        ),
        (
            "var a = { v: 'a' }, b = { v: 'b' }; var o = Object.create(a); \
             function read(x) { return x.v } \
             for (var i = 0; i < 300; i++) read(o); \
             var child = Object.create(o); \
             for (var i = 0; i < 300; i++) read(child); \
             Object.setPrototypeOf(o, b); [read(child), read(o)].join()",
            "b,b",
        ),
        (
            "var oldP = { m: function() { return 'oldm' }, has: 1, \
                           get g() { return 'oldg' }, set s(v) { this.log = 'olds:' + v } }; \
             var newP = { m: function() { return 'newm' }, \
                           get g() { return 'newg' }, set s(v) { this.log = 'news:' + v } }; \
             Object.defineProperty(oldP, 'ro', { get: function() { return 'oldro' }, \
               set: function(v) { this.saved = v }, configurable: true }); \
             Object.defineProperty(newP, 'ro', { value: 1, writable: false, configurable: true }); \
             var o = Object.create(oldP); \
             function callM() { return o.m() } function inHas() { return 'has' in o } \
             function getG() { return o.g } function setS(v) { o.s = v; return o.log } \
             function writeRo(v) { 'use strict'; o.ro = v; return o.saved } \
             for (var i = 0; i < 300; i++) { callM(); inHas(); getG(); setS('w' + i); writeRo('w'); } \
             Object.setPrototypeOf(o, newP); \
             var out = [callM(), inHas(), getG(), setS('after')], threw = false; \
             try { writeRo('new'); } catch (e) { threw = e.name === 'TypeError'; } \
             out.push(threw, o.ro); out.join()",
            "newm,false,newg,news:after,true,1",
        ),
        (
            "var p1 = { a: 1 }, p2 = { b: 2 }, o = Object.create(p1); \
             function keys() { var r = []; for (var k in o) r.push(k); return r.join() } \
             for (var i = 0; i < 300; i++) keys(); var before = keys(); \
             Object.setPrototypeOf(o, p2); [before, keys()].join('|')",
            "a|b",
        ),
        (
            "var other = { [Symbol.iterator]: function*() { yield 'x'; yield 'y'; } }; \
             var arr = [1, 2]; \
             function iterate() { var r = []; for (var v of arr) r.push(v); return r.join() } \
             function spread() { return [...arr].join() } \
             for (var i = 0; i < 300; i++) { iterate(); spread(); } \
             Object.setPrototypeOf(arr, other); [iterate(), spread()].join('|')",
            "x,y|x,y",
        ),
        (
            "class Base { m() { return 'base' } } class Other { m() { return 'other' } } \
             class Sub extends Base {} \
             var a = new Sub(), b = new Sub(); \
             function call(x) { return x.m() } \
             for (var i = 0; i < 300; i++) { call(a); call(b); } \
             Object.setPrototypeOf(Sub.prototype, Other.prototype); [call(a), call(b)].join()",
            "other,other",
        ),
        (
            "class Base { static s() { return 'base' } } \
             class Other { static s() { return 'other' } } \
             class Sub extends Base { static s() { return super.s() + '+sub' } } \
             function call() { return Sub.s() } \
             for (var i = 0; i < 300; i++) call(); \
             Object.setPrototypeOf(Sub, Other); call()",
            "other+sub",
        ),
        (
            "var protoA = { v: 'a' }, protoB = { v: 'b' }; \
             var x = Object.create(protoA), y = Object.create(protoA); \
             function read(o) { return o.v } \
             for (var i = 0; i < 300; i++) { read(x); read(y); } \
             Object.setPrototypeOf(x, protoB); [read(x), read(y)].join()",
            "b,a",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), *expected, "{source}");
    }
}

#[test]
fn own_keys_come_in_specification_order() {
    let rows = [
        ("var a = [1, , 3]; a.x = 1; a[7] = 2; a", "0,2,7,length,x"),
        ("var a = [1, 2]; a.x = 1; a", "0,1,length,x"),
        (
            "var a = []; a[4294967294] = 1; a[4294967295] = 2; a[3] = 3; a",
            "3,4294967294,length,4294967295",
        ),
        (
            "var o = { b: 1, 5: 1, [Symbol.iterator]: 1, a: 1, 2: 1 }; o[1] = 1; o",
            "1,2,5,b,a,Symbol(Symbol.iterator)",
        ),
        (
            "var o = {}; o.b = 1; o[4294967295] = 1; o.a = 1; o[1] = 1; o",
            "1,b,4294967295,a",
        ),
        (
            "Object.assign(new String('ab'), { x: 1, 5: 1 })",
            "0,1,5,length,x",
        ),
        ("var r = /a/; r.x = 1; r", "lastIndex,x"),
        ("Object.assign(new Uint8Array(3), { x: 1 })", "0,1,2,x"),
        (
            "(function (p, q) { arguments[4] = 1; delete arguments[0]; return arguments })(1, 2, 3)",
            "1,2,4,length,callee,Symbol(Symbol.iterator)",
        ),
    ];
    for (source, expected) in rows {
        let keys = run(&format!(
            "Reflect.ownKeys((0, eval)({source:?})).map(String).join()"
        ));
        assert_eq!(keys, expected, "{source}");
    }
}
