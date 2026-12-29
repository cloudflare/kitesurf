// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Results that Chrome 159 and JavaScriptCore agree on. Each expected value was read from both.

use alloc::{format, vec};
use alloc::string::ToString;
use alloc::vec::Vec;

use crate::Engine;

fn assert_results(cases: &[(&str, &str, &str)]) {
    let wrong: Vec<_> = cases
        .iter()
        .filter_map(|&(name, body, expected)| {
            let mut engine = Engine::new().expect("engine");
            let source = format!(
                "(() => {{ try {{ {body} }} catch (e) {{ return 'threw ' + e.name }} }})()"
            );
            let found = engine
                .eval_script(&source)
                .unwrap_or_else(|error| format!("failed: {error}"));
            (found != expected).then(|| format!("{name}: {found}, not {expected}"))
        })
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn array_and_typed_array_steps() {
    assert_results(&[
        (
            "species of Array",
            "class Sub extends Array {}
             Object.defineProperty(Array, Symbol.species, { value: Sub });
             return [[1].slice(), [1].concat([2]), [1].map((v) => v)].map((v) => v instanceof Sub)",
            "true,true,true",
        ),
        (
            "TypedArray.from leaves a failed iterator open",
            "let closed = 0, n = 0;
             const source = { [Symbol.iterator]: () => ({
                 next() { if (n++) throw 0; return { value: 1, done: false } },
                 return() { closed++; return {} },
             }) };
             try { Uint8Array.from(source) } catch {}
             return closed",
            "0",
        ),
        (
            "Array.from makes the target before the iterator",
            "const log = [];
             class C extends Array { constructor(...a) { log.push('construct'); super(...a) } }
             C.from({ get [Symbol.iterator]() {
                 log.push('get');
                 return () => { log.push('call'); return { next: () => ({ done: true }) } };
             } });
             return log",
            "get,construct,call",
        ),
        (
            "indexOf(undefined) after a shrink",
            "const buffer = new ArrayBuffer(4, { maxByteLength: 4 });
             const from = { valueOf() { buffer.resize(1); return 0 } };
             return new Uint8Array(buffer).indexOf(undefined, from)",
            "-1",
        ),
        (
            "read-only length is not converted",
            "const a = Object.defineProperty([], 'length', { writable: false });
             let n = 0; a.length = { valueOf() { n++; return 1 } }; return n",
            "0",
        ),
    ]);
}

#[test]
fn objects_and_functions() {
    assert_results(&[
        (
            "revoked callable proxy",
            "const { proxy, revoke } = Proxy.revocable(function () {}, {}); revoke();
             let called; try { [1].map(proxy) } catch (e) { called = e.name }
             return [typeof proxy, called]",
            "function,TypeError",
        ),
        (
            "async generator keeps a custom prototype object",
            "const g = async function* () {}; const own = {}; g.prototype = own; g();
             return Object.getPrototypeOf(own) === Object.prototype",
            "true",
        ),
        (
            "generator keeps a custom prototype object",
            "function* g() {} const own = { constructor: g }; g.prototype = own; g();
             return Object.getPrototypeOf(own) === Object.prototype",
            "true",
        ),
        (
            "replaced global Symbol",
            "const s = Symbol('x'), proto = Symbol.prototype;
             globalThis.Symbol = { prototype: { toString: () => 'fake' } };
             return [s.toString(), Object.getPrototypeOf(s) === proto]",
            "Symbol(x),true",
        ),
    ]);
}

#[test]
fn json_text() {
    assert_results(&[
        (
            "index keys come first",
            "const o = {}; o['2'] = 2; o['1'] = 1;
             Object.defineProperty(o, 'g', { get: () => 0, enumerable: true });
             return JSON.stringify(o)",
            r#"{"1":1,"2":2,"g":0}"#,
        ),
        (
            "reviver that makes a cycle",
            r#"const x = {}; x.a = x;
             JSON.parse('{"a":1,"b":2}', function (k, v) { if (k === 'a') this.b = x; return v })"#,
            "threw RangeError",
        ),
    ]);
}

#[test]
fn replaced_globals_do_not_change_engine_intrinsics() {
    assert_results(&[
        (
            "replaced Symbol.iterator is ignored by Array.from",
            "const fake = Symbol('fake');
             Symbol = { iterator: fake };
             const items = { length: 0, [fake]() { return { next() { return { done: true }; } }; } };
             return JSON.stringify(Array.from(items))",
            "[]",
        ),
        (
            "replaced Symbol.isConcatSpreadable is ignored by concat",
            "const fake = Symbol('fake');
             Symbol = { isConcatSpreadable: fake };
             return JSON.stringify([1].concat({ [fake]: true, length: 1, 0: 7 }))",
            r#"[1,{"0":7,"length":1}]"#,
        ),
        (
            "replaced Symbol.iterator is ignored by Map",
            "const fake = Symbol('fake');
             Symbol = { iterator: fake };
             const items = { [fake]() { return { next() { return { done: true }; } }; } };
             try { new Map(items); return 'built'; } catch (e) { return e.name; }",
            "TypeError",
        ),
        (
            "replaced RegExp is ignored by string match methods",
            "RegExp = function () { throw new Error('global used'); };
             const matched = 'abc'.match('b');
             const searched = 'abc'.search('b');
             const all = [...'abc'.matchAll('b')];
             return [matched.join(), matched.index, searched, all.length, all[0][0]].join('|');",
            "b|1|1|1|b",
        ),
        (
            "replaced TypeError does not change a TypeError call's prototype",
            "const TE = TypeError;
             TypeError = { prototype: { weird: 1 } };
             const e = TE('m');
             return Object.getPrototypeOf(e) === TE.prototype;",
            "true",
        ),
        (
            "replaced Set, Map and SharedArrayBuffer keep intrinsic prototypes",
            "const RealSet = Set, RealMap = Map, RealSAB = SharedArrayBuffer;
             const setProto = RealSet.prototype, mapProto = RealMap.prototype, sabProto = RealSAB.prototype;
             Set = function () {};
             Map = function () {};
             SharedArrayBuffer = function () {};
             const s = new RealSet([1, 2]);
             const results = [
               s.union(new RealSet([3])),
               s.intersection(new RealSet([2])),
               s.difference(new RealSet([2])),
               s.symmetricDifference(new RealSet([2, 3])),
             ];
             const grouped = RealMap.groupBy([1, 2], (v) => v % 2);
             const sab = new RealSAB(8);
             return [
               results.every((r) => Object.getPrototypeOf(r) === setProto),
               Object.getPrototypeOf(grouped) === mapProto,
               Object.getPrototypeOf(sab) === sabProto,
             ].join();",
            "true,true,true",
        ),
        (
            "page sees its own replaced global",
            "Math = { floor() { return 7; } };
             return Math.floor(2.5);",
            "7",
        ),
    ]);
}

#[test]
fn from_async_uses_intrinsic_floor_and_global_object() {
    let cases = [
        (
            "replaced Math.floor",
            "Math = { floor() { return 99; } };
             var out = 'pending';
             Array.fromAsync({ length: 2.5, 0: 'a', 1: 'b' })
               .then(function (v) { out = v.length + ':' + v.join(''); });",
            "2:ab",
        ),
        (
            "replaced globalThis.globalThis",
            "var original = globalThis;
             globalThis.globalThis = { fake: true };
             var out = 'pending';
             Array.fromAsync({ length: 1, 0: 'a' },
               function (v) { out = this === original; return v; }, null);",
            "true",
        ),
    ];
    for (name, setup, expected) in cases {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(setup)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let found = engine
            .eval_script("out")
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(found, expected, "{name}");
    }
}

#[test]
fn calls_with_many_written_arguments() {
    for count in [250, 255, 256, 300, 1000, 5000] {
        let list = vec!["1"; count].join(",");
        let expected = count.to_string();
        let calls = [
            format!("const f = (...a) => a.length; return f({list})"),
            format!("const o = {{ f: (...a) => a.length }}; return o.f({list})"),
            format!(
                "class C {{ constructor(...a) {{ this.n = a.length }} }} return new C({list}).n"
            ),
            format!("return eval('((...a) => a.length)({list})')"),
            format!("return [...(((...a) => a)({list}))].length"),
        ];
        for call in &calls {
            assert_results(&[(&format!("{count}: {}", &call[..30]), call, &expected)]);
        }
    }
}
