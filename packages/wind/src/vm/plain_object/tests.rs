// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Every shortcut has to give what the general path gives, so most cases run on an object with a
//! shape and on one without.

use alloc::format;
use alloc::string::String;

use crate::Engine;
use crate::counters::{Event, total};
use crate::value::ShapeId;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn has_shape(engine: &mut Engine, expression: &str) -> bool {
    let source = format!("globalThis.probe = {expression}; 0");
    engine.eval_script(&source).expect(&source);
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.atoms.intern("probe");
    let value = vm.global_binding(atom).expect("probe").value;
    vm.heap.shape_of(value.as_object().expect("object")) != ShapeId::DICT
}

#[test]
fn definitions_that_a_shape_can_describe_keep_it() {
    let mut engine = Engine::new().expect("engine");
    for expression in [
        "Object.defineProperty({}, 'a', { value: 1 })",
        "Object.defineProperty({ a: 1, b: 2 }, 'a', { enumerable: false })",
        "Object.defineProperties({ a: 1 }, { a: { writable: false }, b: { value: 1 } })",
        "Object.defineProperty(function () {}, 'prototype', { writable: false })",
        "Object.defineProperty([1], 'tag', { value: 1 })",
        "Object.create({}, { a: { value: 1 } })",
        "Object.defineProperty({}, 'a', { get() {} })",
        "Object.defineProperty({}, 'a', { get() {}, set() {} })",
        "Object.freeze({ get a() { return 1 } })",
        "Object.freeze({ get a() { return 1 }, set a(v) {} })",
        "Object.freeze({ a: 1, b: 2 })",
        "Object.seal(Object.freeze({ a: 1 }))",
        "Object.assign({}, { a: 1, b: 2 })",
        "Object.getOwnPropertyDescriptor({ a: 1 }, 'a')",
        "Object.fromEntries([['a', 1]])",
        "(function f(a) {}).bind(null, 1)",
        "Object.keys",
        "Math",
    ] {
        assert!(has_shape(&mut engine, expression), "{expression}");
    }
    for expression in [
        "Object.defineProperty({}, '5', { value: 1 })",
        "Object.defineProperty([1], 'length', { writable: false })",
    ] {
        assert!(!has_shape(&mut engine, expression), "{expression}");
    }
}

const COMPARE: &str = "
    const log = [];
    const attempt = (f) => { try { f() } catch (error) { log.push(error.name) } };
    const show = (o) => Reflect.ownKeys(o).map((key) => {
        const { value, get, ...flags } = Object.getOwnPropertyDescriptor(o, key);
        const bits = Object.values(flags).map((flag) => flag === true ? 1 : 0).join('');
        return String(key) + (get ? 'get' : value) + ':' + bits;
    }).join();
    const makers = [
        () => ({ a: 1, b: 2, c: 3 }),
        () => { const o = { get x() { return 0 }, a: 1, b: 2, c: 3 }; delete o.x; return o },
        () => { const o = { x: 0, a: 1, b: 2, c: 3 }; delete o.x; return o },
    ];
    const run = (change) => makers.map((make) => {
        log.length = 0; const o = make(); change(o); return [show(o), ...log].join('|') });
";

#[test]
fn changes_do_the_same_with_and_without_a_shape() {
    for (change, expected) in [
        ("o.d = 4; o.a = 5", "a5:111,b2:111,c3:111,d4:111"),
        ("delete o.b; o.b = 7", "a1:111,c3:111,b7:111"),
        (
            "o['d' + 1] = 4; delete o['d' + 1]; o['a' + ''] = 9",
            "a9:111,b2:111,c3:111",
        ),
        (
            "Object.defineProperty(o, 'd', { value: 4 })",
            "a1:111,b2:111,c3:111,d4:000",
        ),
        (
            "Object.defineProperty(o, 'b', { enumerable: false }); o.b = 3",
            "a1:111,b3:101,c3:111",
        ),
        (
            "Object.defineProperty(o, 'b', { writable: false }); attempt(() => { o.b = 3 })",
            "a1:111,b2:011,c3:111|TypeError",
        ),
        (
            "Object.defineProperty(o, 'b', { configurable: false }); \
             attempt(() => delete o.b); attempt(() => delete o.none); \
             attempt(() => Object.defineProperty(o, 'b', { enumerable: false }))",
            "a1:111,b2:110,c3:111|TypeError|TypeError",
        ),
        (
            "Object.freeze(o); attempt(() => { o.a = 2 }); attempt(() => { o.z = 2 }); \
             attempt(() => delete o.a); log.push(Object.isFrozen(o))",
            "a1:010,b2:010,c3:010|TypeError|TypeError|TypeError|true",
        ),
        (
            "Object.seal(o); o.a = 2; attempt(() => delete o.a); attempt(() => { o.z = 2 }); \
             log.push(Object.isSealed(o), Object.isFrozen(o))",
            "a2:110,b2:110,c3:110|TypeError|TypeError|true|false",
        ),
        (
            "Object.preventExtensions(o); attempt(() => { o.z = 1 }); delete o.c",
            "a1:111,b2:111|TypeError",
        ),
        (
            "o[Symbol.for('s')] = 1; o[5] = 2; o['x' + 1] = 3; log.push(5 in o, 'x1' in o)",
            "52:111,a1:111,b2:111,c3:111,x13:111,Symbol(s)1:111|true|true",
        ),
        (
            "Object.assign(o, { b: 5, d: 6 }, null, { d: 7 }, 'z')",
            "0z:111,a1:111,b5:111,c3:111,d7:111",
        ),
        (
            "log.push(...['a', 'z', 'toString', 'a' + 1, 5, Symbol.iterator] \
                .map((key) => o.hasOwnProperty(key) && Object.hasOwn(o, key)))",
            "a1:111,b2:111,c3:111|true|false|false|false|false|false",
        ),
        (
            "log.push(Object.keys(o).join(''), Object.values(o).join(''), \
                 Object.entries(o).join(';'))",
            "a1:111,b2:111,c3:111|abc|123|a,1;b,2;c,3",
        ),
    ] {
        let source = format!(
            "(() => {{ 'use strict'; {COMPARE} \
             const seen = run((o) => {{ {change} }}); \
             return seen.every((one) => one === seen[0]) ? seen[0] \
                 : seen.join(' differs from ') }})()"
        );
        assert_eq!(eval(&source), expected, "{change}");
    }
}

#[test]
fn assigning_runs_what_setters_getters_and_prototypes_ask_for() {
    for (source, expected) in [
        (
            "const source = { get a() { delete source.b; \
                 Object.defineProperty(source, 'c', { enumerable: false }); return 1 }, b: 2, c: \
                 3, d: 4 }; \
             Object.keys(Object.assign({}, source)).join()",
            "a,d",
        ),
        (
            "const source = { get a() { Object.defineProperty(source, 'h', { enumerable: true }); \
                 return 1 } }; \
             Object.defineProperty(source, 'h', { value: 2, configurable: true }); \
             Object.keys(Object.assign({}, source)).join()",
            "a,h",
        ),
        (
            "const source = { a: 1, b: 2 }, target = { set a(v) { source.b = v + 10 } }; \
             Object.assign(target, source).b",
            "11",
        ),
        (
            "const source = JSON.parse('{\"__proto__\":{\"x\":5},\"y\":1}'); \
             const target = Object.assign({}, source), copy = { z: 0, ...source }; \
             [target.x, Object.keys(target), copy.x, Object.keys(copy)].join()",
            "5,y,,z,__proto__,y",
        ),
        (
            "let seen; Object.defineProperty(Object.prototype, 'late', { set(v) { seen = v }, \
                 configurable: true }); \
             const target = Object.assign({}, { late: 3 }), copy = { a: 1, ...{ late: 4 } }; \
             delete Object.prototype.late; [seen, Object.keys(target).length, copy.late].join()",
            "3,0,4",
        ),
        (
            "const parent = Object.defineProperty({}, 'fixed', { value: 1 }), child = \
                 Object.create(parent); \
             let name; try { Object.assign(child, { free: 1, fixed: 2 }) } catch (e) { name = \
             e.name } \
             child.fixed = 3; child['fix' + 'ed'] = 4; [name, child.free, child.fixed, \
             Object.keys(child)].join()",
            "TypeError,1,1,free",
        ),
        (
            "const s = Symbol('s'), target = Object.assign({}, { [s]: 1, a: 2 }); [target[s], \
                 target.a].join()",
            "1,2",
        ),
        (
            "Object.keys(Object.assign({ z: 1 }, { 2: 'b', 1: 'a', c: 0 })).join()",
            "1,2,z,c",
        ),
        (
            "class P { #hidden = 1; shown = 2; read() { return this.#hidden } } \
             const p = new P(), copy = Object.assign({}, p), more = { a: 0, ...p }; \
             [Object.keys(copy), Object.keys(more), p.read()].join()",
            "shown,a,shown,1",
        ),
        (
            "const { a, ...rest } = { a: 1, b: 2, c: 3 }; const all = { b: 0, ...rest, ...null, \
                 d: 4 }; \
             JSON.stringify([rest, all])",
            "[{\"b\":2,\"c\":3},{\"b\":2,\"c\":3,\"d\":4}]",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn descriptors_are_read_and_created_as_specified() {
    for (source, expected) in [
        (
            "const d = Object.create({ value: 1, enumerable: 'yes' }, { writable: { get: () => 0 \
                 } }); \
             JSON.stringify(Object.getOwnPropertyDescriptor(Object.defineProperty({}, 'a', d), \
             'a'))",
            "{\"value\":1,\"writable\":false,\"enumerable\":true,\"configurable\":false}",
        ),
        (
            "const seen = []; Object.defineProperty({}, 'a', new Proxy({ value: 1 }, { \
                 has(t, k) { seen.push('has ' + k); return k in t }, \
                 get(t, k) { seen.push('get ' + k); return t[k] } })); seen.join()",
            "has enumerable,has configurable,has value,get value,has writable,has get,has set",
        ),
        (
            "Object.prototype.get = () => 1; let name; \
             try { Object.defineProperty({}, 'a', { value: 1 }) } catch (e) { name = e.name } \
             delete Object.prototype.get; name",
            "TypeError",
        ),
        (
            "let hits = 0; Object.defineProperty(Object.prototype, 'value', { set() { hits++ }, \
                 configurable: true }); \
             const d = Object.getOwnPropertyDescriptor({ a: 1 }, 'a'); delete \
             Object.prototype.value; \
             [d.value, Object.keys(d), hits].join()",
            "1,value,writable,enumerable,configurable,0",
        ),
        (
            "const get = () => 1, o = Object.defineProperty({}, 'a', { get }); \
             const d = Object.getOwnPropertyDescriptor(o, 'a'); \
             [d.get === get, 'set' in d, d.set, Object.keys(d)].join()",
            "true,true,,get,set,enumerable,configurable",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn readers_notice_a_definition_on_a_prototype() {
    let source = "class A {} class B extends A {} const b = new B(), seen = []; \
        const read = () => { for (let i = 0; i < 3; i++) b.v; seen.push(b.v) }; read(); \
        const define = (o, d) => { Object.defineProperty(o, 'v', { configurable: true, ...d }); \
        read() }; \
        define(A.prototype, { value: 1 }); define(A.prototype, { value: 2 }); \
        define(B.prototype, { value: 3 }); define(B.prototype, { get: () => 4 }); \
        delete B.prototype.v; read(); define(A.prototype, { writable: true }); \
        A.prototype.v = 5; read(); b.v = 6; read(); Object.freeze(A.prototype); \
        const c = new B(); c.v = 7; seen.push(c.v); seen.join()";
    assert_eq!(eval(source), ",1,2,3,4,2,2,5,6,5");
}

#[test]
fn asking_for_unknown_names_does_not_store_them() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var o = { a: 1, k7: 2 }; function ask(n) { let found = 0; \
             for (let i = 0; i < n; i++) found += o.hasOwnProperty('k' + i) + Object.hasOwn(o, \
             'q' + i); \
             return found } ask(3)",
        )
        .expect("setup");
    let before = engine.realm().vm.atoms.live_len();
    assert_eq!(engine.eval_script("ask(200)").expect("ask"), "1");
    let stored = engine.realm().vm.atoms.live_len() - before;
    assert!(stored < 5, "{stored} names");
}

#[test]
fn a_string_is_looked_up_by_its_text_only_once() {
    let interns = |turns: u32| {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var text = 'some longer text, and part of it is a key'; \
                 var keys = ['key_' + text.length, text.slice(5, 11), text + '!', 'caf\u{e9}', \
                 '\u{3b1}\u{3b2}', 'k', '']; \
                 var o = {}; for (const key of keys) o[key] = 1; \
                 function spin(n) { let sum = 0; for (let i = 0; i < n; i++) { \
                 for (const key of keys) { o[key] = i; sum += o[key] + (key in o) + \
                 o.hasOwnProperty(key) } \
                 for (const key in o) sum += o[key]; \
                 for (const key of Object.keys(o)) sum += o[key] } return sum } spin(2)",
            )
            .expect("setup");
        let before = total(Event::Intern);
        engine.eval_script(&format!("spin({turns})")).expect("spin");
        total(Event::Intern) - before
    };
    assert_eq!(interns(50), interns(1));
}

#[test]
fn a_name_has_one_string_that_knows_its_atom() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.atoms.intern("a name to list");
    let key = crate::vm::atom_key_value(vm, atom);
    assert_eq!(crate::vm::atom_key_value(vm, atom), key);
    let before = total(Event::Intern);
    let id = key.as_string().expect("string");
    assert_eq!(crate::vm::ops::string_to_atom(vm, id), atom);
    assert_eq!(total(Event::Intern), before);
    for text in ["", "x", "7"] {
        let atom = vm.atoms.intern(text);
        let key = crate::vm::atom_key_value(vm, atom).as_string();
        assert_eq!(key, atom.static_text());
        assert_eq!(
            key.map(|id| vm.heap.strings.to_rust_string_lossy(id))
                .as_deref(),
            Some(text)
        );
    }
}

#[test]
fn a_used_key_finds_the_same_as_a_new_string() {
    let source = "const makers = [() => ({}), () => ({ 0: 'x', '01': 'y' }), () => [1, 2], \
        () => new Uint8Array(2), () => new String('ab'), () => new Proxy([3], {}), \
        () => function f() {}]; \
        const texts = ['0', '01', '-0', '1', '1.5', '4294967294', '4294967295', '4294967296', \
            'NaN', 'length', '', ' ', '\\ud800', 'caf\u{e9}', 'name']; \
        const wrong = []; \
        const probe = (o, key) => { const seen = []; const step = (f) => { \
            try { seen.push(String(f())) } catch (e) { seen.push(e.name) } }; \
            step(() => o[key()]); step(() => key() in o); step(() => o[key()] = 1); \
            step(() => o[key()]); step(() => Object.hasOwn(o, key())); \
            step(() => Object.keys(o).join()); step(() => delete o[key()]); \
            step(() => o[key()]); step(() => key() in o); return seen.join('|') }; \
        makers.forEach((make, i) => { for (const text of texts) { \
            const used = probe(make(), () => text); \
            const fresh = probe(make(), () => ('x' + text).slice(1)); \
            if (used !== fresh) wrong.push([i, text, used, fresh].join()) } }); \
        wrong.join(';')";
    assert_eq!(eval(source), "");
}

#[test]
fn an_object_used_as_a_key_is_converted_once_each_time() {
    let source = "let calls = 0; const key = { toString() { calls++; return 'k' + 1 } }; \
        const o = {}, symbol = Symbol('k1'); o[symbol] = 'symbol'; o[key] = 'text'; \
        [o[key], o[symbol], o.k1, o.hasOwnProperty(key), calls].join()";
    assert_eq!(eval(source), "text,symbol,text,true,3");
}

#[test]
fn large_maps_keep_their_order_while_keys_come_and_go() {
    let source = "const map = {}, model = new Map(); let seed = 7; \
        for (let i = 0; i < 5000; i++) { seed = seed * 48271 % 2147483647; \
            const key = 'key' + seed % 150; \
            if ((seed >> 8) % 5 < 2) { delete map[key]; model.delete(key) } else { map[key] = i; \
            model.set(key, i) } } \
        let wrong = 0; for (let i = 0; i < 150; i++) wrong += map['key' + i] !== model.get('key' \
        + i); \
        const same = Object.keys(map).join() === [...model.keys()].join(); [wrong, same, \
        model.size > 50].join()";
    assert_eq!(eval(source), "0,true,true");
}

/// Checks `Object.hasOwn` and `hasOwnProperty` on shaped, dictionary, indexed, and accessor
/// objects, including `undefined` values, inherited names, symbols, and never-stored keys.
#[test]
fn has_own_answers_for_shapes_dicts_elements_and_accessors() {
    let mut engine = Engine::new().expect("engine");
    let setup = "
        const sym = Symbol.toStringTag, missSym = Symbol('m');
        const proto = { inh: 9 };
        const shaped = Object.create(proto);
        shaped.a = 1; shaped.u = undefined; shaped[sym] = 2;
        const indexed = { 0: 'e', a: 1 };
        const dict = {};
        for (let i = 0; i < 80; i++) dict['k' + i] = i;
        dict.u = undefined; delete dict.k0;
        const acc = { get g() { throw new Error('getter called') }, set s(_) {}, u: undefined };
        const both = (o, k) => Object.hasOwn(o, k) && Object.prototype.hasOwnProperty.call(o, k);
        const neither = (o, k) => !Object.hasOwn(o, k) && !Object.prototype.hasOwnProperty.call(o, k);
    ";
    engine.eval_script(setup).expect("setup");
    assert!(has_shape(&mut engine, "shaped"));
    assert!(!has_shape(&mut engine, "dict"));
    let check = "(() => {
        let ok = true;
        for (let i = 0; i < 4; i++) {
            const fresh = 'never_' + 'stored_' + i;
            ok = ok
                && both(shaped, 'a') && both(shaped, 'u') && both(shaped, sym)
                && neither(shaped, 'inh') && neither(shaped, 'missing')
                && neither(shaped, missSym) && neither(shaped, fresh)
                && shaped.hasOwnProperty('a') && !shaped.hasOwnProperty('inh')
                && both(indexed, '0') && both(indexed, 'a')
                && neither(indexed, '1') && neither(indexed, fresh)
                && both(dict, 'k42') && both(dict, 'u')
                && neither(dict, 'k0') && neither(dict, 'missing') && neither(dict, fresh)
                && both(acc, 'g') && both(acc, 's') && both(acc, 'u')
                && neither(acc, 'missing') && neither(acc, fresh);
        }
        return ok;
    })()";
    assert_eq!(engine.eval_script(check).expect("check"), "true");
}

#[test]
fn has_own_handles_arrays_functions_regexps_builtins_indices_and_primitives() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                "[Object.hasOwn(/a/, 'lastIndex'), (/a/).hasOwnProperty('lastIndex')].join(',')"
            )
            .expect("lastIndex"),
        "true,true"
    );
    let source = r#"(() => {
        let ok = true;
        const both = (o, k) =>
            Object.hasOwn(o, k) && Object.prototype.hasOwnProperty.call(o, k);
        const neither = (o, k) =>
            !Object.hasOwn(o, k) && !Object.prototype.hasOwnProperty.call(o, k);
        const holey = [1, , 3];
        ok = ok
            && both(holey, 0) && both(holey, '0')
            && both(holey, 'length')
            && neither(holey, 1) && neither(holey, '1')
            && neither(holey, -1) && neither(holey, 'foo');
        const customArr = [10];
        customArr.extra = 2;
        ok = ok
            && both(customArr, 0) && both(customArr, 'extra')
            && both(customArr, 'length')
            && neither(customArr, 'miss');
        const dictArr = [10];
        Object.defineProperty(dictArr, '0', {
            get() { return 10; },
            enumerable: true,
        });
        ok = ok
            && both(dictArr, 0) && both(dictArr, '0')
            && neither(dictArr, 1) && neither(dictArr, '1')
            && neither(dictArr, 'miss');
        function fn(a) {}
        fn.tag = 1;
        ok = ok
            && both(fn, 'length') && both(fn, 'name')
            && both(fn, 'prototype') && both(fn, 'tag')
            && neither(fn, 'miss');
        function named() {}
        delete named.name;
        ok = ok
            && both(named, 'length') && both(named, 'prototype')
            && neither(named, 'name') && neither(named, 'miss');
        const arrow = (a) => a;
        ok = ok
            && both(arrow, 'length') && both(arrow, 'name')
            && neither(arrow, 'prototype') && neither(arrow, 'miss');
        const bound = fn.bind(null, 1);
        ok = ok
            && both(bound, 'length') && both(bound, 'name')
            && neither(bound, 'prototype') && neither(bound, 'miss');
        ok = ok
            && both(Math.max, 'length') && both(Math.max, 'name')
            && neither(Math.max, 'prototype') && neither(Math.max, 'miss');
        const rx = /a/;
        rx.custom = 1;
        ok = ok
            && both(rx, 'lastIndex') && both(rx, 'custom')
            && neither(rx, 'source') && neither(rx, 'miss');
        const date = new Date(0);
        ok = ok && neither(date, 'getTime') && neither(date, 'miss');
        const map = new Map();
        ok = ok && neither(map, 'size') && neither(map, 'miss');
        const set = new Set();
        ok = ok && neither(set, 'size') && neither(set, 'miss');
        const err = new Error('x');
        ok = ok && both(err, 'stack') && neither(err, 'miss');
        const typed = new Uint8Array(2);
        ok = ok
            && both(typed, 0) && both(typed, '0')
            && neither(typed, 2) && neither(typed, 'miss');
        const boxed = new String('ab');
        ok = ok
            && both(boxed, 0) && both(boxed, 1)
            && both(boxed, 'length')
            && neither(boxed, 2) && neither(boxed, 'miss');
        const argsRes = (function () {
            const args = arguments;
            return [
                both(args, 0), both(args, 1), both(args, 2), both(args, 'length'),
            ].join(',');
        })(1, 2);
        ok = ok && argsRes === 'true,true,false,true';
        let trapHits = 0;
        const proxied = new Proxy({ a: 1 }, {
            getOwnPropertyDescriptor(t, k) {
                trapHits++;
                return Reflect.getOwnPropertyDescriptor(t, k);
            },
        });
        ok = ok && both(proxied, 'a');
        ok = ok && trapHits === 2;
        ok = ok
            && neither(42, 'a') && neither(true, 'a')
            && neither(Symbol('x'), 'a') && neither(1n, 'a')
            && both('ab', '0') && both('ab', 'length') && neither('ab', '2');
        const log = [];
        const keyObj = { toString() { log.push('key'); return 'k'; } };
        try {
            Object.hasOwn(null, keyObj);
            log.push('ho:ok');
        } catch (e) {
            log.push('ho:' + e.name);
        }
        try {
            Object.prototype.hasOwnProperty.call(null, keyObj);
            log.push('hop:ok');
        } catch (e) {
            log.push('hop:' + e.name);
        }
        const primKey = Object.hasOwn(42, keyObj);
        ok = ok
            && primKey === false
            && log.join(',') === 'ho:TypeError,key,hop:TypeError,key';
        return [ok, trapHits, primKey, argsRes, log.join(',')].join('|');
    })()"#;
    assert_eq!(
        engine.eval_script(source).expect("has own"),
        "true|2|false|true,true,false,true|ho:TypeError,key,hop:TypeError,key"
    );
}
