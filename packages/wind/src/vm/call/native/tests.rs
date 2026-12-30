// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A shortcut must do what its function does. `Reflect.apply` always calls the function, so
//! most tests compare the two on every kind of operand.

use std::cell::{Cell, RefCell};
use alloc::{format, vec};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::{MARKS, Native, Shortcut};
use crate::builtins::typed_array::view;
use crate::counters::{Event, total};
use crate::host::{HostHandle, HostHooks};
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::Vm;
use crate::{ElementsKind, Engine, eval_fresh};

#[path = "parse_call_tests.rs"]
mod parse_call_tests;
#[path = "search_pred_tests.rs"]
mod search_pred_tests;
#[path = "text_methods_tests.rs"]
mod text_methods_tests;

const COMPARE: &str = r#"
    const bad = [];
    const show = (value, self) => {
        if (value === self && typeof value === 'object') return 'self';
        if (Object.is(value, -0)) return '-0';
        return typeof value + ' ' + (typeof value === 'object' && value ? '' : String(value));
    };
    const direct = [
        (f, self) => f.call(self),
        (f, self, a) => f.call(self, a),
        (f, self, a, b) => f.call(self, a, b),
        (f, self, a, b, c) => f.call(self, a, b, c),
        (f, self, a, b, c, d) => f.call(self, a, b, c, d),
    ];
    const same = (f, one, two, args) => {
        let found, expected;
        try { found = show(direct[args.length](f, one, ...args), one) } catch (e) { found = String(e) }
        try { expected = show(Reflect.apply(f, two, args), two) } catch (e) { expected = String(e) }
        if (found !== expected) {
            const shown = [one, ...args].map((value) => typeof value + ' ' + show(value)).join();
            bad.push(f.name + ' of ' + shown + ' is ' + found + ', not ' + expected);
        }
    };
"#;

/// Runs `source` in a function, which reports each difference between a shortcut and its
/// function in `bad`.
fn compare(source: &str) {
    let source = format!("(() => {{ {COMPARE} {source}; return bad.join(' | ') }})()");
    let differences = eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(differences, "");
}

fn run(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn every_shortcut_belongs_to_a_built_in() {
    let engine = Engine::new().expect("engine");
    let vm = &engine.realm().vm;
    let objects = vm
        .native_objects
        .iter()
        .filter_map(|value| value.as_object());
    let marked = objects
        .filter_map(|id| Native::find(vm, id))
        .filter(|native| native.shortcut.0 != 0)
        .count();
    let named: usize = MARKS.iter().map(|(_, methods)| methods.len()).sum();
    // Generator, collection, and array iterator next sit outside MARKS, while BigInt is absent
    // from native_objects so normalize_native_metadata leaves its constructible flag intact.
    assert_eq!(marked, named + 3);
    let bigint = vm
        .atoms
        .find("BigInt")
        .and_then(|atom| vm.global_binding(atom))
        .and_then(|binding| binding.value.as_object())
        .and_then(|id| Native::find(vm, id))
        .expect("BigInt");
    assert_eq!(bigint.shortcut, Shortcut::BIGINT_CALL);
    let next = vm.intrinsics.generator.next.expect("next");
    let next = Native::find(vm, next).expect("built-in");
    assert_eq!(next.shortcut, Shortcut::NEXT);
    let map_next = vm.intrinsics.map_iterator.next.expect("map next");
    assert_eq!(
        Native::find(vm, map_next).expect("built-in").shortcut,
        Shortcut::MAP_ITER_NEXT
    );
    let set_next = vm.intrinsics.set_iterator.next.expect("set next");
    assert_eq!(
        Native::find(vm, set_next).expect("built-in").shortcut,
        Shortcut::SET_ITER_NEXT
    );
    let array_next = vm.intrinsics.array_iterator.next.expect("array next");
    assert_eq!(
        Native::find(vm, array_next).expect("built-in").shortcut,
        Shortcut::ARRAY_ITER_NEXT
    );
}

#[test]
fn the_usual_operands_need_no_call() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        "var list = [1, 2, 3], words = ['a', 'b'], mixed = [{}, 1], o = { x: 1 }, key = {},
             p = new Proxy(o, {}), lp = new Proxy(list, {}),
             map = new Map([[1, 2], ['k', 3]]), set = new Set([1]), weak = new WeakMap([[key, 1]]),
             has = Object.prototype.hasOwnProperty, text = 'some text', pair = [3, 4], holes = ['a', 'b', , 'c'],
             dv = new DataView(new ArrayBuffer(16)),
             dt = new Date(951827696789),
             steps = (function* () { for (;;) yield 1 })();
         function largest() { return Math.max.apply(Math, arguments) }",
    );
    for body in [
        "Math.floor(i / 2) + Math.ceil(i / 2) + Math.trunc(i / 2) + Math.round(i / 2)",
        "Math.abs(-i) + Math.sqrt(i) + Math.imul(i, 3)",
        "Math.min(i, 2) + Math.max(i, 2.5)",
        "Math.max.apply(null, pair) + Math.max.call(null, i, 1)",
        "Math.max(...pair) + largest(i, 2)",
        "text.charCodeAt(i) + text.charAt(i) + String.fromCharCode(65 + i)",
        "text.toLowerCase() + text.toUpperCase() + 'Hello'.toLowerCase()",
        "'a-b-c'.replace('-', '+') + text.replace('z', 'y') + 'a-b-c'.replace('-', '123456789012345')",
        "o.hasOwnProperty('x') && has.call(o, 'x') && Object.hasOwn(o, 'y')",
        "Array.isArray(list) || Array.isArray(o) || Array.isArray(i)",
        "list.push(i); list.push(i / 2); list.pop()",
        "words.indexOf('b') + mixed.indexOf(1) + list.indexOf(3)",
        "words.includes('c') || mixed.includes(1)",
        "holes.indexOf('b') + holes.includes('a')",
        "words.join('-') + list.slice.length + pair.join()",
        "map.set(i, i); map.get('k') + map.get(i); map.has(100)",
        "set.add(i); set.has(i)",
        "weak.set(key, i); weak.get(key); weak.has(o)",
        "Date.now()",
        "Reflect.get(o, 'x') + Reflect.get(o, 'y', key); Reflect.has(o, 'x') && Reflect.has(o, 'y')",
        "Reflect.get(list, '0') + Reflect.get(list, 'length')",
        "Reflect.has(list, '0') && Reflect.has(list, 'length')",
        "Reflect.set(o, 'x', i) && Reflect.set(o, 'x', i, p) && Reflect.set(list, '0', i, lp)",
        "dv.setFloat64(0, i + 0.5, true); dv.getFloat64(0, true)",
        "dt.getFullYear() + dt.getMonth() + dt.getDate() + dt.getDay() + dt.getHours() + dt.getMinutes() + dt.getSeconds() + dt.getMilliseconds()",
        "dt.setTime(dt.getTime() + 1000)",
        "String(i) + String(text)",
        "parseInt('42', 10) + parseInt(' -12px') + parseInt(i) + parseInt(i / 2)",
        "Number() + Number('42') + Number(' -7 ') + Number(i) + Number(true) + Number(null)",
        "Object.prototype.toString.call(o) + Object.prototype.toString.call(list) + \
         Object.prototype.toString.call(map) + Object.prototype.toString.call(dt) + \
         Object.prototype.toString.call(null) + Object.prototype.toString.call(i)",
        "steps.next().value",
    ] {
        run(
            &mut engine,
            &format!("function spin(n) {{ for (let i = 0; i < n; i++) {{ {body} }} }} spin(3)"),
        );
        let before = total(Event::BuiltinCall);
        run(&mut engine, "spin(10)");
        assert_eq!(total(Event::BuiltinCall) - before, 0, "{body}");
    }
}

/// A collection or a change of any prototype makes the engine forget whether prototypes have
/// indices. The function would then read all their names again, for the sake of one value.
#[test]
fn arrays_grow_without_calls_while_prototypes_change() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var list = []; function add(v) { list.push(v); list[list.length] = v } add(0)";
    run(&mut engine, setup);
    let far = "Object.defineProperty(Object.prototype, 5000, { set() {}, configurable: true }); 0";
    for change in ["0", far] {
        run(&mut engine, change);
        for _ in 0..5 {
            engine.realm_mut().vm.heap.shapes.bump_all_proto_epochs();
            let before = total(Event::BuiltinCall);
            run(&mut engine, "add(1)");
            assert_eq!(total(Event::BuiltinCall) - before, 0, "{change}");
        }
    }
    assert_eq!(run(&mut engine, "list.length"), "22");
}

#[test]
fn date_and_string_shortcuts_agree_with_the_functions() {
    compare(
        r#"const times = [0, -0, 1, -1, -86400000, 951827696789, -2208988800000, 8.64e15, -8.64e15, NaN];
         const getters = [Date.prototype.getTime, Date.prototype.getFullYear, Date.prototype.getMonth,
             Date.prototype.getDate, Date.prototype.getDay, Date.prototype.getHours, Date.prototype.getMinutes,
             Date.prototype.getSeconds, Date.prototype.getMilliseconds];
         for (const t of times) for (const g of getters) same(g, new Date(t), new Date(t), []);
         for (const r of [{}, null, undefined, 0, '2000']) for (const g of getters) same(g, r, r, []);
         for (const v of [0, -0, 1.9, -1.9, 8.64e15, 8.64e15 + 1, NaN, Infinity, '1000', undefined,
             { valueOf: () => 5 }]) {
             const a = new Date(0), b = new Date(0);
             same(Date.prototype.setTime, a, b, [v]);
             if (!Object.is(a.getTime(), b.getTime())) bad.push('setTime ' + v);
         }
         same(Date.prototype.setTime, new Date(0), new Date(0), []);
         same(Date.prototype.setTime, {}, {}, [0]);
         for (const v of ['', 'abc', 0, -0, 9, 10, -1, 42, 1234567, 12345678, -2147483648, 2147483647,
             1.5, NaN, null, undefined, true, Symbol('s'), { toString: () => 'obj' }])
             same(String, undefined, undefined, [v]);
         same(String, undefined, undefined, []);
         same(String, undefined, undefined, [1, 2]);"#,
    );
    assert_eq!(
        eval_fresh(
            "const s = new String(42); [typeof s, s.valueOf(), String(42), typeof String(42)].join()"
        )
        .unwrap(),
        "object,42,42,string"
    );
}

struct TzHost {
    offset_ms: Cell<i32>,
}

impl HostHooks<Vm> for TzHost {
    fn local_tz_offset_ms(&self, _utc_ms: f64) -> i32 {
        self.offset_ms.get()
    }
}

#[test]
fn date_shortcuts_respect_host_timezone_offset() {
    let mut realm = Realm::new().expect("realm");
    let mut host = TzHost {
        offset_ms: Cell::new(3_600_000),
    };
    let eval_text = |realm: &mut Realm, host: &mut TzHost, source: &str| {
        let value = realm.eval_value(source, host).expect(source);
        let id = value.as_string().expect("string");
        realm.vm.heap.strings.to_rust_string_lossy(id)
    };
    let fields = "[d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(), d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds()].join()";
    assert_eq!(
        eval_text(
            &mut realm,
            &mut host,
            &format!("var d = new Date(0); {fields}"),
        ),
        "1970,0,1,4,1,0,0,0"
    );
    host.offset_ms.set(-18_000_000);
    assert_eq!(
        eval_text(&mut realm, &mut host, fields),
        "1969,11,31,3,19,0,0,0"
    );
    host.offset_ms.set(0);
    assert_eq!(
        eval_text(&mut realm, &mut host, &format!("d.setTime(-1); {fields}"),),
        "1969,11,31,3,23,59,59,999"
    );
}

#[test]
fn numbers_agree_with_the_functions() {
    compare(
        "const values = [0, -0, 1, -1, 0.5, -0.5, 1.5, 2.5, -2.5, 0.49999999999999994, 2147483647,
             -2147483648, 2147483648, -2147483649, 4294967296.5, 1e300, 5e-324, NaN, Infinity,
             -Infinity, '3', 'x', '', null, undefined, true, [2], {}, 7n, Symbol.iterator];
         const { floor, ceil, trunc, round, abs, sqrt, min, max, imul } = Math;
         for (const f of [floor, ceil, trunc, round, abs, sqrt]) {
             same(f, Math, Math, []);
             for (const a of values) same(f, Math, Math, [a]);
             same(f, null, null, [2.5, 1]);
         }
         const few = [0, -0, -1, 1.5, 2147483647, 4294967297, NaN, -Infinity, '3', undefined, 7n];
         for (const f of [min, max, imul]) {
             same(f, Math, Math, []);
             same(f, Math, Math, [3, 1, 2]);
             for (const a of few) { same(f, Math, Math, [a]); for (const b of few) same(f, Math, Math, [a, b]) }
         }",
    );
}

#[test]
fn text_agrees_with_the_functions() {
    compare(
        "const join = (a, b) => a + b;
         const rope = join('a text that is much too long to be copied ', 'when it is joined');
         const texts = ['abc', '', 'x', '\\u00e9', 'caf\\u00e9', '\\u6f22\\u5b57x', '\\ud83d\\ude00', rope,
             'xabcdefghijkx'.slice(1, 12), new String('ab'), 512, null, undefined, {}];
         const positions = [0, 1, 2, 50, -1, 1.5, -0, NaN, '1', undefined, 4294967296, { valueOf: () => 1 }];
         for (const f of [''.charCodeAt, ''.charAt]) for (const text of texts) {
             same(f, text, text, []);
             for (const at of positions) same(f, text, text, [at]);
         }
         for (const code of [65, 0, 233, 0x6f22, 65601, -1, 65.5, '66', undefined, 3n])
             same(String.fromCharCode, null, null, [code]);
         same(String.fromCharCode, null, null, []);
         same(String.fromCharCode, null, null, [72, 105]);",
    );
}

#[test]
fn text_case_and_replace_agree_with_the_functions() {
    compare(
        "const join = (a, b) => a + b;
         const rope = join('Hello World Over Fourteen ', 'Chars Here');
         const texts = ['', 'a', 'A', 'hello', 'Hello World', '0123456789ABCD',
             '0123456789ABCDE', 'a-b-c', 'caf\\u00e9', 'CAF\\u00c9', 'stra\\u00dfe',
             '\\u039f\\u0394\\u039f\\u03a3', '\\ud83d\\ude00Ab', rope,
             'xHello Worldx'.slice(1, 12), new String('AbC'), 42, null, undefined, {}];
         for (const f of [''.toLowerCase, ''.toUpperCase]) for (const text of texts) {
             same(f, text, text, []);
             same(f, text, text, [1]);
         }
         const replaceTexts = ['', 'a', 'a-b-c', '0123456789AB-DE', 'caf\\u00e9', rope,
             new String('a-b'), null];
         const pats = ['', '-', 'a', 'z', '\\u00e9', /-/g, null,
             { toString: () => '-' }, { [Symbol.replace]: () => 'sym' }];
         const withs = ['', '+', '$&', '$$', '0123456789ABCDEF', '\\u00e9',
             (m) => '<' + m + '>'];
         for (const text of replaceTexts) {
             same(''.replace, text, text, []);
             for (const pat of pats) {
                 same(''.replace, text, text, [pat]);
                 for (const with_ of withs) same(''.replace, text, text, [pat, with_]);
             }
         }",
    );
}

#[test]
fn own_properties_agree_with_the_functions() {
    compare(
        "const sparse = { get a() { return 1 }, b: 2, c: 3 }; delete sparse.a;
         const trap = () => { throw new RangeError('trap') };
         const targets = [{ a: 1, b: 2 }, {}, sparse, Object.create({ a: 1 }), Object.create(null),
             { 7: 1, '07': 2, '-1': 3, [Symbol.iterator]: 4 }, Object.freeze({ a: 1 }), { get a() { return 1 } },
             [1, 2], 'text', function f(a) {}, class { static a() {} }, Math.max, new Proxy({ a: 1 }, {}),
             new Proxy({}, { getOwnPropertyDescriptor: trap }), new String('ab'), /a/g, new Uint8Array(2),
             new Error('x'), new Map(), Math, globalThis, (function () { return arguments })(1), null, 5];
         const keys = ['a', 'b', 'length', '0', '7', 7, '07', -1, '-1', 'name', 'prototype', 'lastIndex', 'stack',
             'PI', '', 'xax'.slice(1, 2), Symbol.iterator, null, { toString: () => 'a' }, { toString: trap }];
         const has = {}.hasOwnProperty;
         for (const target of targets) {
             same(has, target, target, []);
             for (const key of keys) { same(has, target, target, [key]); same(Object.hasOwn, 0, 0, [target, key]) }
         }
         const revoked = Proxy.revocable([], {}); revoked.revoke();
         for (const value of [...targets, new Proxy([], {}), revoked.proxy, Array.prototype])
             same(Array.isArray, Array, Array, [value]);
         same(Array.isArray, Array, Array, []);",
    );
}

/// Only a getter can tell which receiver it was given.
/// Everything that is not a plain object has more to say than its names.
#[test]
fn reflection_agrees_with_the_functions() {
    // Zeal collects for every list of arguments, so there each target gets every third key. The
    // next one starts one key later, and all of them have their turn.
    let stride = if cfg!(feature = "gc_zeal") { "3" } else { "1" };
    compare(
        &"const trap = () => { throw new RangeError('trap') };
         const targets = [{ a: 1 }, {}, Object.create({ a: 2 }), Object.create({ a: undefined }),
             Object.create(null), Object.freeze({ a: 5 }), { get a() { return this.v }, v: 3 },
             { set a(v) {} }, { 7: 1, [Symbol.iterator]: 4 }, [7], [], [1, , 3], Object.freeze([1, 2]),
             new Proxy({ a: 4 }, {}), new Proxy({}, { get: trap, has: trap }), Object.create(new Proxy({ a: 6 }, {})),
             function f(a) {}, new String('ab'), new Uint8Array(2), /a/g, null, undefined, 5, 'text'];
         const keys = ['a', 'missing', '0', '7', 7, 'length', 'xax'.slice(1, 2), Symbol.iterator, null, undefined,
             { toString: () => 'a' }, { toString: trap }];
         for (const f of [Reflect.get, Reflect.has]) targets.forEach((target, at) => {
             same(f, Reflect, Reflect, []);
             same(f, Reflect, Reflect, [target]);
             for (let i = at % STRIDE; i < keys.length; i += STRIDE) {
                 same(f, Reflect, Reflect, [target, keys[i]]);
                 same(f, null, null, [target, keys[i], { v: 6 }]);
             }
         })"
        .replace("STRIDE", stride),
    );
}

#[test]
fn reflect_set_agrees_with_the_function() {
    let stride = if cfg!(feature = "gc_zeal") { "3" } else { "1" };
    compare(
        &"const trap = () => { throw new RangeError('trap') };
         const base = (target) => typeof target === 'object' && target !== null ? target : {};
         const targets = [
             () => ({ a: 1 }), () => ({}), () => Object.create({ a: 2 }), () => Object.create(null),
             () => Object.freeze({ a: 1 }), () => Object.seal({ a: 1 }), () => Object.preventExtensions({ a: 1 }),
             () => Object.defineProperty({}, 'r', { value: 1, writable: false }),
             () => ({ set a(v) { this.seen = v } }),
             () => Object.create({ set a(v) { this.seen = v } }),
             () => Object.create({ get a() { return 1 } }),
             () => [1, 2], () => [1, , 3], () => Object.freeze([1, 2]), () => Object.seal([1, 2]),
             () => Object.preventExtensions([1, 2]), () => new Proxy({ a: 1 }, {}), () => new Uint8Array(2),
             () => null, () => 5];
         const keys = [() => 'a', () => 'b', () => 'r', () => '0', () => '1', () => '5', () => 'length',
             () => Symbol.iterator, () => ({ toString: () => 'a' }), () => ({ toString: trap })];
         const receivers = [
             (target) => target,
             (target) => new Proxy(base(target), {}),
             (target) => new Proxy(base(target), { defineProperty: trap }),
             (target) => new Proxy(base(target), { getOwnPropertyDescriptor: trap }),
             () => new Proxy({}, {}),
             () => undefined,
             () => 5,
             (target) => { const revoked = Proxy.revocable(base(target), {}); revoked.revoke(); return revoked.proxy }];
         const state = (target) => {
             if (typeof target !== 'object' || target === null) return String(target);
             return Reflect.ownKeys(target).map((key) => {
                 const desc = Reflect.getOwnPropertyDescriptor(target, key);
                 if (!desc) return String(key) + ':none';
                 const flags = [desc.writable ? 1 : 0, desc.enumerable ? 1 : 0, desc.configurable ? 1 : 0].join('');
                 return String(key) + ':' + (desc.get ? 'get' : show(desc.value, target)) + flags;
             }).join('|');
         };
         const attempt = (f) => { try { return 'ok ' + f() } catch (e) { return 'error ' + e.name } };
         const check = (makeTarget, makeKey, makeReceiver, count) => {
             const one = makeTarget(), two = makeTarget();
             const keyOne = makeKey(), keyTwo = makeKey();
             const argsOne = count === 2 ? [one, keyOne] : count === 3 ? [one, keyOne, 9]
                 : [one, keyOne, 9, makeReceiver(one)];
             const argsTwo = count === 2 ? [two, keyTwo] : count === 3 ? [two, keyTwo, 9]
                 : [two, keyTwo, 9, makeReceiver(two)];
             const found = attempt(() => Reflect.set(...argsOne));
             const expected = attempt(() => Reflect.apply(Reflect.set, Reflect, argsTwo));
             if (found !== expected || state(one) !== state(two)) {
                 bad.push('Reflect.set ' + found + ' ' + state(one) + ' != ' + expected + ' ' + state(two));
             }
         };
         targets.forEach((makeTarget, at) => {
             for (let i = at % STRIDE; i < keys.length; i += STRIDE) {
                 check(makeTarget, keys[i], receivers[0], 2);
                 check(makeTarget, keys[i], receivers[0], 3);
                 for (const receiver of receivers) check(makeTarget, keys[i], receiver, 4);
             }
         })"
        .replace("STRIDE", stride),
    );
}

#[test]
fn arrays_agree_with_the_functions() {
    for (method, arguments) in [
        ("push", "[], [5], [5, 6], [1.5], ['s'], [undefined]"),
        ("pop", "[], [1]"),
        (
            "indexOf",
            "[], [2], [undefined], ['b'], [NaN], [1, 1], [-0]",
        ),
        (
            "includes",
            "[], [2], [undefined], ['b'], [NaN], [1, 1], [-0]",
        ),
        (
            "join",
            "[], ['-'], ['\\u00e9'], [''], [0], [{}], ['a', 'b']",
        ),
    ] {
        compare(&format!(
            "const makers = [() => [], () => [1, 2, 3], () => [1.5, 2, NaN], () => ['a', 'b', null], () => [1, , 3],
                 () => [2, 1, ,], () => [undefined, {{ toString: () => 'o' }}, [1, [2]]], () => Object.freeze([1]),
                 () => Object.seal(['b']), () => Object.preventExtensions([1, 2]),
                 () => Object.defineProperty([1, 2], 'length', {{ writable: false }}),
                 () => Object.defineProperty([1, 2], 1, {{ get: () => 9, configurable: true }}),
                 () => Object.assign([1, 2], {{ extra: 1 }}), () => new (class extends Array {{}})(1, 2, 3),
                 () => Object.setPrototypeOf([1, , 3], [0, 2]), () => Object.create([1, 2]),
                 () => ({{ length: 2, 0: 'b', 1: 2 }}), () => (function () {{ return arguments }})(1, 2),
                 () => new Uint8Array([1, 2]), () => new Proxy([1, 2], {{}}), () => 'ab', () => null];
             const state = (value) => Object.getOwnPropertyNames(Object(value)).map((name) => {{
                 const property = Object.getOwnPropertyDescriptor(Object(value), name);
                 return name + ' ' + show(property.value) + property.writable;
             }}).join();
             for (const make of makers) for (const args of [{arguments}]) {{
                 const one = make(), two = make();
                 same([].{method}, one, two, args);
                 if (state(one) !== state(two)) bad.push(make + ' leaves ' + state(one));
             }}"
        ));
    }
}

#[test]
fn collections_agree_with_the_functions() {
    compare(
        "const key = {}, text = (a) => 'a longer key ' + a;
         const keys = [1, 1.5, -0, 0, NaN, 'a', 'ba'.slice(1), text(1), text(1), '\\u00e9', key, Symbol.iterator,
             10n, 2n * 5n, undefined, null, true, 2147483648];
         for (const [make, names] of [[() => new Map, ['get', 'has', 'set']], [() => new Set, ['has', 'add']],
             [() => new WeakMap, ['get', 'has', 'set']]]) {
             const one = make(), two = make();
             for (const round of [1, 2]) for (const name of names) {
                 same(one[name], one, two, []);
                 for (const key of keys) same(one[name], one, two, [key, round]);
             }
             if (one.size === undefined) continue;
             const list = (all) => [...all.entries()].flat().map((value) => show(value)).join();
             if (list(one) !== list(two)) bad.push(list(one));
             for (const name of names) for (const self of [new Map, new Set, new WeakMap, {}, [], null, 5,
                 make().constructor.prototype, new Proxy(make(), {})]) same(one[name], self, self, [key]);
         }
         for (const name of ['get', 'has', 'set']) same(new WeakMap()[name], new Map, new Map, [key]);",
    );
}

#[test]
fn numbers_that_are_pushed_stay_unboxed() {
    let mut engine = Engine::new().expect("engine");
    let source = "(() => { const list = []; list.push(1.5); list.push(2); return list })()";
    let list = engine.eval_value(source).expect("list").as_object();
    let heap = &engine.realm().vm.heap;
    let elements = list.and_then(|id| heap.elements_of(id)).expect("elements");
    let kind = heap.elements.get(elements).expect("kind");
    assert!(matches!(kind, ElementsKind::PackedF64(data) if data == &[1.5, 2.0]));
}

/// The mark is part of the function and not of its name, so it follows a function that a page
/// moves and is not there for one that a page puts in its place.
#[test]
fn a_page_can_replace_and_move_the_methods() {
    let source = "(() => {
        const calls = () => [Math.floor(2.5), [1].push(2), 'a'.charCodeAt(0), new Map([[1, 2]]).get(1), ({ a: 1 }).hasOwnProperty('a')];
        for (let i = 0; i < 3; i++) calls();
        const { floor } = Math, { get } = Map.prototype;
        Math.floor = Math.ceil;
        Array.prototype.push = function () { return 'push' + this.length };
        String.prototype.charCodeAt = (at) => 'at' + at;
        Map.prototype.get = function (key) { return get.call(this, key) + 1 };
        Object.prototype.hasOwnProperty = floor;
        return calls().join();
    })()";
    assert_eq!(eval_fresh(source).expect("calls"), "3,push1,at0,3,NaN");
}

#[test]
fn an_error_is_thrown_where_the_call_is() {
    let source = "(() => {
        const seen = [], get = Map.prototype.get;
        for (const self of [new Map([[1, 'one']]), {}, null, new Map([[1, 2]])]) {
            try { seen.push([0, get.call(self, 1), 9].length + ':' + get.call(self, 1)) } catch (e) { seen.push(e.name) }
        }
        try { [1].join(Symbol()) } catch (e) { seen.push(e.name) }
        return seen.join();
    })()";
    let expected = "3:one,TypeError,TypeError,3:2,TypeError";
    assert_eq!(eval_fresh(source).expect("errors"), expected);
}

/// A collection cuts the registers off behind the running function. The arguments of its last
/// call are then followed by nothing, which must not turn into a slow call for ever.
#[test]
fn shortcuts_still_apply_where_the_registers_end() {
    let mut engine = Engine::new().expect("engine");
    let source = "(function () { let text, sum = 0;
        for (let i = 0; i < 6000; i++) { if (i % 1000 === 0) text = 'x'.repeat(200000 + i); sum += Math.abs(-1) }
        return sum + text.length })()";
    let collections = engine.realm().vm.heap.gc_count();
    let before = total(Event::BuiltinCall);
    assert_eq!(run(&mut engine, source), "211000");
    assert!(engine.realm().vm.heap.gc_count() > collections);
    assert_eq!(total(Event::BuiltinCall) - before, 0);
}

#[test]
fn three_and_four_argument_builtins_agree_with_reflect_apply() {
    compare(
        "const dvOne = new DataView(new ArrayBuffer(16)), dvTwo = new DataView(new ArrayBuffer(16));
         same(DataView.prototype.setFloat64, dvOne, dvTwo, [0, 1.5, true]);
         same(DataView.prototype.setFloat64, dvOne, dvTwo, [0, 1.5, false]);
         same(DataView.prototype.setFloat64, dvOne, dvTwo, [16, 1.5, true]);
         same(Object.defineProperty, {}, {}, ['x', { value: 1, configurable: true }]);
         const lockedOne = {}, lockedTwo = {};
         Object.defineProperty(lockedOne, 'x', { value: 1 });
         Object.defineProperty(lockedTwo, 'x', { value: 1 });
         same(Object.defineProperty, lockedOne, lockedTwo, ['x', { value: 2 }]);
         const target = {}, receiver = { kept: 1 };
         same(Reflect.set, Reflect, Reflect, [target, 'x', 5, receiver]);
         same(Reflect.set, Reflect, Reflect, [target, 'y', 6, target]);
         same(String.prototype.replace, 'abc', 'abc', ['b', 'x']);
         same(String.prototype.replace, 'abc', 'abc', ['b', 'x', 'ignored']);
         same(Array.prototype.splice, [1, 2, 3], [1, 2, 3], [1, 2, 9]);
         same(Array.prototype.splice, [1, 2, 3], [1, 2, 3], [0, 2, 9, 8]);",
    );
}

#[test]
fn three_argument_builtins_work_where_the_registers_end() {
    let mut engine = Engine::new().expect("engine");
    let source = "(function () { const ab = new ArrayBuffer(16), dv = new DataView(ab); \
        let text, sum = 0; for (let i = 0; i < 6000; i++) { \
            if (i % 1000 === 0) text = 'x'.repeat(200000 + i); \
            dv.setFloat64(0, 2.5, true); sum++ } \
        return sum + '|' + text.length + '|' + dv.getFloat64(0, true) })()";
    let collections = engine.realm().vm.heap.gc_count();
    assert_eq!(run(&mut engine, source), "6000|205000|2.5");
    assert!(engine.realm().vm.heap.gc_count() > collections);
}

#[test]
fn dataview_float64_shortcuts_agree_with_the_functions() {
    compare(
        "const abOne = new ArrayBuffer(24), abTwo = new ArrayBuffer(24);
         const dvOne = new DataView(abOne), dvTwo = new DataView(abTwo);
         const set = DataView.prototype.setFloat64, get = DataView.prototype.getFloat64;
         const bytes = (ab) => Array.from(new Uint8Array(ab)).join();
         for (const little of [true, false]) {
             for (const value of [1.5, -0, NaN, Infinity, -Infinity, 0, 123456789.5]) {
                 same(set, dvOne, dvTwo, [0, value, little]);
                 same(get, dvOne, dvTwo, [0, little]);
                 if (bytes(abOne) !== bytes(abTwo)) bad.push('bytes ' + little + ' ' + value);
             }
         }
         same(set, dvOne, dvTwo, [0, 1.5]);
         same(get, dvOne, dvTwo, [0]);
         same(set, dvOne, dvTwo, [1.5, 3.25, true]);
         same(get, dvOne, dvTwo, [1.5, true]);
         same(set, dvOne, dvTwo, [16, 1.5, true]);
         same(set, dvOne, dvTwo, [17, 1.5, true]);
         same(get, dvOne, dvTwo, [16, true]);
         same(set, dvOne, dvTwo, [-1, 1.5, true]);
         same(get, dvOne, dvTwo, [-1, true]);
         same(set, dvOne, dvTwo, ['0', 1.5, true]);
         same(get, dvOne, dvTwo, ['0', true]);
         same(set, dvOne, dvTwo, [{ valueOf() { return 0 } }, 1.5, true]);
         same(get, dvOne, dvTwo, [{ valueOf() { return 0 } }, true]);
         same(set, dvOne, dvTwo, [0, { valueOf() { return 1.5 } }, true]);
         same(set, dvOne, dvTwo, [0, '1.5', true]);
         same(set, dvOne, dvTwo, [0, 1.5, { valueOf() { return true } }]);
         same(get, dvOne, dvTwo, [0, { valueOf() { return true } }]);
         same(set, dvOne, dvTwo, [0, 1.5, 0]);
         same(get, dvOne, dvTwo, [0, 0]);
         same(set, dvOne, dvTwo, [0, 1.5, 1]);
         same(get, dvOne, dvTwo, [0, 1]);
         const detachedOne = new DataView(new ArrayBuffer(16));
         const detachedTwo = new DataView(new ArrayBuffer(16));
         detachedOne.buffer.transfer();
         detachedTwo.buffer.transfer();
         same(set, detachedOne, detachedTwo, [0, 1.5, true]);
         same(get, detachedOne, detachedTwo, [0, true]);
         const resizedOne = new ArrayBuffer(8, { maxByteLength: 16 });
         const resizedTwo = new ArrayBuffer(8, { maxByteLength: 16 });
         const rvOne = new DataView(resizedOne), rvTwo = new DataView(resizedTwo);
         same(set, rvOne, rvTwo, [0, 1.5, true]);
         same(get, rvOne, rvTwo, [0, true]);
         resizedOne.resize(10); resizedTwo.resize(10);
         same(set, rvOne, rvTwo, [1, 2.5, false]);
         same(get, rvOne, rvTwo, [1, false]);
         resizedOne.resize(6); resizedTwo.resize(6);
         same(set, rvOne, rvTwo, [0, 3.5, true]);
         same(get, rvOne, rvTwo, [0, true]);",
    );
}

#[test]
fn dataview_float64_shortcuts_refuse_immutable_buffers() {
    let body = "const immutableOne = new DataView(new ArrayBuffer(8).transferToImmutable());
        const immutableTwo = new DataView(new ArrayBuffer(8).transferToImmutable());
        const set = DataView.prototype.setFloat64, get = DataView.prototype.getFloat64;
        same(set, immutableOne, immutableTwo, [0, 1.5, true]);
        same(get, immutableOne, immutableTwo, [0, true]);
        const attempts = [
            () => immutableOne.setFloat64(0, 1.5, true),
            () => set.call(immutableOne, 0, 1.5, true),
            () => Reflect.apply(set, immutableOne, [0, 1.5, true]),
        ];
        const results = attempts.map((attempt) => {
            try { return 'ok ' + attempt() } catch (error) { return 'error ' + error.name }
        });
        results.push(immutableOne.getFloat64(0, true));
        return results.join('|') + ';' + bad.join(' | ');";
    let source = format!("(() => {{ {COMPARE} {body} }})()");
    let result = crate::eval_fresh_with_options(&source, crate::RealmOptions::with_proposals())
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(result, "error TypeError|error TypeError|error TypeError|0;");
}

#[test]
fn dataview_float64_shortcuts_keep_conversion_order() {
    let source = "(() => {
        const dv = new DataView(new ArrayBuffer(16)), seen = [];
        let setError, getError, valueError, message;
        try {
            dv.setFloat64({ valueOf() { seen.push('set offset'); return 16 } },
                { valueOf() { seen.push('set value'); return 1 } }, true);
        } catch (e) { setError = e.name }
        try {
            dv.getFloat64({ valueOf() { seen.push('get offset'); return 16 } }, true);
        } catch (e) { getError = e.name }
        try {
            dv.setFloat64(16, { valueOf() { seen.push('value after number offset'); return 1 } },
                true);
        } catch (e) { valueError = e.name }
        try {
            dv.setFloat64(16, { valueOf() { throw new RangeError('converted') } }, true);
        } catch (e) { message = e.message }
        return [seen.join('|'), setError, getError, valueError, message].join(';');
    })()";
    assert_eq!(
        eval_fresh(source).expect("order"),
        concat!(
            "set offset|set value|get offset|value after number offset;",
            "RangeError;RangeError;RangeError;converted"
        )
    );
}

struct HostBytes {
    bytes: RefCell<Vec<u8>>,
    reads: Cell<u32>,
    writes: Cell<u32>,
}

impl HostHooks<Vm> for HostBytes {
    fn host_buffer_len(&mut self, _vm: &mut Vm, _h: HostHandle) -> Option<(u32, bool)> {
        Some((self.bytes.borrow().len() as u32, false))
    }

    fn host_buffer_read(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        offset: u32,
        out: &mut [u8],
    ) -> bool {
        self.reads.set(self.reads.get() + 1);
        let bytes = self.bytes.borrow();
        let start = offset as usize;
        let Some(slice) = bytes.get(start..start + out.len()) else {
            return false;
        };
        out.copy_from_slice(slice);
        true
    }

    fn host_buffer_write(&mut self, _vm: &mut Vm, _h: HostHandle, offset: u32, src: &[u8]) -> bool {
        self.writes.set(self.writes.get() + 1);
        let mut bytes = self.bytes.borrow_mut();
        let start = offset as usize;
        let Some(dst) = bytes.get_mut(start..start + src.len()) else {
            return false;
        };
        dst.copy_from_slice(src);
        true
    }
}

#[test]
fn dataview_float64_shortcuts_use_host_buffers() {
    let mut realm = Realm::new().expect("realm");
    let mut host = HostBytes {
        bytes: RefCell::new(vec![0; 16]),
        reads: Cell::new(0),
        writes: Cell::new(0),
    };
    let ab_proto = realm.vm.intrinsics.array_buffer_proto.expect("ab proto");
    let buffer = view::alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(1),
        16,
        16,
        false,
        false,
        false,
        Some(ab_proto),
    );
    realm.vm.root_temp(Value::from_object(buffer));
    let dv_proto = realm.vm.intrinsics.data_view_proto.expect("dv proto");
    let dv = view::alloc_external_data_view(
        &mut realm.vm,
        buffer,
        0,
        16,
        Some(dv_proto),
        HostHandle::new(2),
    );
    realm.vm.root_temp(Value::from_object(dv));
    let atom = realm.vm.intern("dv");
    realm.vm.declare_global(atom, Value::from_object(dv), true);
    let source = "for (let i = 0; i < 4; i++) dv.setFloat64(0, 1.5, true); \
        dv.getFloat64(0, true)";
    let value = realm.eval_value(source, &mut host).expect("eval");
    assert_eq!(value.as_f64(), Some(1.5));
    assert!(host.reads.get() > 0);
    assert!(host.writes.get() > 0);
    assert_eq!(&host.bytes.borrow()[..8], &1.5f64.to_le_bytes());
}

#[test]
fn a_limited_budget_is_spent_alike() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var list = Array.from({ length: 60 }, (_, i) => 'item' + i)";
    run(&mut engine, setup);
    for (short, full) in [
        ("list.join('ab')", "Reflect.apply(list.join, list, ['ab'])"),
        (
            "list.indexOf('x')",
            "Reflect.apply(list.indexOf, list, ['x'])",
        ),
    ] {
        for fuel in [1, 1000] {
            let mut spend = |source: &str| {
                engine.realm_mut().vm.reset_fuel(fuel);
                let result = engine.eval_script(source).map_err(|error| error.kind);
                (result, engine.realm().vm.fuel)
            };
            assert_eq!(spend(short), spend(full), "{short} with {fuel}");
        }
    }
}

#[test]
fn to_fixed_shortcut_matches_reflect_apply() {
    let values = [
        "0",
        "-0",
        "1.005",
        "1.25",
        "1.45",
        "-1.5",
        "2.5",
        "-1e-300",
        "5e-324",
        "1 / 7",
        "1e20",
        "1e21",
        "4503599627370495.5",
        "4503599627370496",
        "NaN",
        "Infinity",
        "-Infinity",
        "new Number(1.5)",
        "'not a number'",
        "undefined",
    ];
    let args = [
        "[]",
        "[0]",
        "[1]",
        "[2]",
        "[3]",
        "[10]",
        "[11]",
        "[20]",
        "[-1]",
        "[101]",
        "[2.7]",
        "[-0.5]",
        "[NaN]",
        "[Infinity]",
        "[\"2\"]",
        "[{ valueOf() { return 2 } }]",
        "[2, 99]",
    ];
    let mut source = String::new();
    for value in values {
        for args in args {
            source.push_str(&format!(
                "same(Number.prototype.toFixed, {value}, {value}, {args});\n"
            ));
        }
    }
    compare(&source);
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        "var v = 1.5; function spin(n) { for (let i = 0; i < n; i++) { (i / 7).toFixed(2); (i).toFixed() } } spin(3)",
    );
    let before = total(Event::BuiltinCall);
    run(&mut engine, "spin(10)");
    assert_eq!(total(Event::BuiltinCall) - before, 0);
    run(
        &mut engine,
        "function call(d) { return v.toFixed(d) } call(2)",
    );
    run(
        &mut engine,
        "Number.prototype.toFixed = function (d) { return 'x' + d }",
    );
    assert_eq!(run(&mut engine, "call(2)"), "x2");
}
#[cfg(feature = "local-number-formatters")]
#[test]
fn code_point_at_slice_parse_int_and_number_to_string_match_builtins() {
    compare(
        r#"
        const cpValues = ['abc', 'caf\u00e9', '\u{1F0A1}x\uD83D', 'a'.repeat(20) + '\u{1F0A1}',
            new String('ab'), 123, null];
        const cpArgs = [[], [undefined], [0], [1], [2], [3], [-1], [1.5], ['0'], [NaN],
            [{ valueOf() { return 1 } }]];
        for (const v of cpValues) for (const a of cpArgs)
            same(String.prototype.codePointAt, v, v, a);
        const sliceValues = ['abcdef', '0123456789abcdef'.repeat(6), '\u{1F0A1}ab',
            new String('abcd')];
        const sliceArgs = [[], [undefined], [1], [-2], [1, 4], [-4, -1], [4, 2],
            [-2147483648, 3], [0, 1], [95, 99], [1.5, '4'],
            [{ valueOf() { return 1 } }, undefined]];
        for (const v of sliceValues) for (const a of sliceArgs)
            same(String.prototype.slice, v, v, a);
        const numValues = [0, -0, 42, -255, 1.5, NaN, Infinity, new Number(42), 'x'];
        const radixArgs = [[], [undefined], [10], [16], [2], [36], [1], [37], [NaN], ['16'],
            [{ valueOf() { return 16 } }]];
        for (const v of numValues) for (const a of radixArgs)
            same(Number.prototype.toString, v, v, a);
        const parseValues = ['42', '  -0x1f', '101', '', 42, -3.9, null,
            { toString() { return '77' } }];
        const parseRadices = [undefined, 0, 10, 16, 2, 36, 1, 37, '16'];
        for (const v of parseValues) for (const r of parseRadices)
            same(parseInt, undefined, undefined, [v, r]);
        "#,
    );
    let spot = r#"(() => {
        const long = "0123456789abcdef".repeat(6);
        return [
            "\u{1F0A1}x\uD83D".codePointAt(0), "\u{1F0A1}x\uD83D".codePointAt(1),
            "\u{1F0A1}x\uD83D".codePointAt(2), "\u{1F0A1}x\uD83D".codePointAt(3),
            "\u{1F0A1}x\uD83D".codePointAt(-1), "\u{1F0A1}x\uD83D".codePointAt(),
            long.slice(1, 5), long.slice(95, 99), long.slice(-2147483648, 3), long.slice(4, 2),
            (-0).toString(), (-0).toString(16), (-255).toString(16),
            parseInt("  -0x1f"), parseInt("101", 2), parseInt("z", 36),
        ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(spot).expect("spot"),
        "127137|56481|120|55357||127137|1234|f|012||0|0|-ff|-31|5|35"
    );
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"var long = "0123456789abcdef".repeat(6);
           function spin(n) { for (let i = 0; i < n; i++) {
               "\u{1F0A1}x".codePointAt(0); long.slice(1, 5); (42).toString(16);
               parseInt("42", 10); Math.random();
           } } spin(3)"#,
    );
    let before = total(Event::BuiltinCall);
    run(&mut engine, "spin(10)");
    assert_eq!(total(Event::BuiltinCall) - before, 0);
}

#[test]
fn regexp_exec_and_test_shortcuts_match_spec_and_guards() {
    let source = r#"(() => {
        const out = [], log = [];
        const re = /([a-z]+)(\d*)/g, m = re.exec("ab12 cd");
        out.push([m[0], m[1], m[2], m.index, m.input, m.groups, re.lastIndex, m[3],
            RegExp.lastMatch].join(","));
        out.push([RegExp.$1, RegExp.$2, RegExp.lastMatch].join(","));
        const sticky = /a/y, st = sticky.test("ab"), stickyIndex = sticky.lastIndex;
        const global = /a/g, g1 = global.test("aba"), g2 = global.test("aba");
        const globalIndex = global.lastIndex, g3 = global.test("aba");
        out.push([st, stickyIndex, g1, globalIndex, g3, global.lastIndex].join(","));
        const objRe = /abc/g;
        objRe.lastIndex = { valueOf() { log.push("li"); return 1; } };
        const om = objRe.exec("xabc");
        out.push([om[0], om.index, objRe.lastIndex, log.join("|")].join(","));
        let frozenError;
        try { Object.freeze(/a/g).exec("a"); } catch (e) { frozenError = e.name; }
        out.push(frozenError);
        const dm = /(?<k>a)/d.exec("ba");
        out.push([dm[0], dm.groups.k, dm.indices[0].join("-")].join(","));
        const cr = /a/g;
        cr.compile("b", "g");
        const cm = cr.exec("ab");
        out.push([cm[0], cm.index, cr.lastIndex].join(","));
        class SubRx extends RegExp {
            exec(s) { log.push("sub"); return super.exec(s); }
        }
        const sub = new SubRx("a", "g");
        out.push([sub.test("a"), log.join("|")].join(","));
        let calls = 0;
        const original = RegExp.prototype.exec;
        RegExp.prototype.exec = function(s) { calls++; return original.call(this, s); };
        const patched = /a/, patchedResult = patched.test("a");
        RegExp.prototype.exec = original;
        out.push([patchedResult, calls].join(","));
        return out.join(" ; ");
    })()"#;
    assert_eq!(
        eval_fresh(source).expect("regexp"),
        concat!(
            "ab12,ab,12,0,ab12 cd,,4,,ab12 ; ab,12,ab12 ; true,1,true,3,false,0 ; ",
            "abc,1,4,li ; TypeError ; a,a,1-2 ; b,1,2 ; true,li|sub ; true,1"
        )
    );
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"const re = /([a-z]+)(\d*)/y; const rt = /[a-z]+/g;
           function spin(n) { for (let i = 0; i < n; i++) {
               re.lastIndex = 0; re.exec("ab12"); rt.lastIndex = 0; rt.test("ab12");
           } } spin(3)"#,
    );
    let before = total(Event::BuiltinCall);
    run(&mut engine, "spin(10)");
    assert_eq!(total(Event::BuiltinCall) - before, 0);
    run(
        &mut engine,
        r#"var s = "a".repeat(80) + "!", rx = /(?:a|a)*$/y; rx.exec("a");"#,
    );
    run(&mut engine, "rx.lastIndex = 1");
    engine.realm_mut().vm.reset_fuel(2_000);
    let error = engine.eval_script("rx.exec(s)").expect_err("fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert_eq!(run(&mut engine, "rx.lastIndex"), "1");
}
