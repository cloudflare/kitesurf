// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builtins hold values in Rust locals while page code runs. Each case collects inside that
//! page code, then allocates, so a value that nothing roots is freed and its cell used again.

use super::young_tests::{engine, run};
use crate::error::ErrorKind;
use crate::heap::SlabClass;
use crate::value::{ShapeId, Value};
use crate::vm::{CallFrame, MAX_CALL_DEPTH};
use crate::{DefaultHost, Engine};

fn root_len(engine: &mut Engine) -> usize {
    engine.realm_mut().vm.heap.roots.len()
}

const REUSE: &str = "function reuse() {
    full();
    const junk = [];
    for (let i = 0; i < 64; i++) junk.push({ junk: i }, () => i, [i]);
    return junk.length;
}";

fn assert_kept(name: &str, source: &str, expected: &str) {
    let mut engine = engine();
    run(&mut engine, &format!("{REUSE}; 0"));
    let source = format!("(() => {{ try {{ {source} }} catch (e) {{ return 'threw ' + e }} }})()");
    assert_eq!(run(&mut engine, &source), expected, "{name}");
}

#[test]
fn set_methods_keep_the_functions_of_a_set_like_object() {
    let like = "const like = {
        size: 9,
        get has() { return (v) => v !== 2 },
        get keys() { reuse(); return () => { reuse(); return [2, 7].values() } },
    }; const set = new Set([1, 2, 3]);";
    for (method, expected) in [
        ("union", "1,2,3,7"),
        ("intersection", "1,3"),
        ("difference", "2"),
        ("symmetricDifference", "1,3,7"),
    ] {
        let source = format!("{like} return [...set.{method}(like)].join()");
        assert_kept(method, &source, expected);
    }
    for (method, expected) in [("isSubsetOf", "false"), ("isDisjointFrom", "false")] {
        assert_kept(
            method,
            &format!("{like} return set.{method}(like)"),
            expected,
        );
    }
    let source = format!("{like} like.size = 2; return set.isSupersetOf(like)");
    assert_kept("isSupersetOf", &source, "false");
}

#[test]
fn define_properties_keeps_descriptor_values_until_it_defines_them() {
    let props = "const props = {
        get a() { return { get value() { return { tag: 'a' } }, enumerable: true } },
        get b() { return { get: (() => { const tag = 'b'; return () => ({ tag }) })() } },
        get c() { reuse(); return { value: 1 } },
    };";
    for define in [
        "Object.defineProperties({}, props)",
        "Object.create(null, props)",
    ] {
        let source = format!("{props} const o = {define}; return [o.a.tag, o.b.tag, o.c].join()");
        assert_kept(define, &source, "a,b,1");
    }
}

#[test]
fn typed_arrays_keep_the_values_of_an_iterable() {
    let iterable = "let n = 0; const iterable = { [Symbol.iterator]: () => ({ next() {
        reuse();
        const value = { valueOf: ((v) => () => { reuse(); return v })(n) };
        return { value, done: n++ === 3 };
    } }) };";
    for make in ["new Float32Array(iterable)", "Float32Array.from(iterable)"] {
        assert_kept(make, &format!("{iterable} return {make}.join()"), "0,1,2");
    }
}

#[test]
fn flat_keeps_a_boxed_receiver_while_it_converts_the_depth() {
    let source = "String.prototype.flat = Array.prototype.flat;
        return 'ab'.flat({ valueOf() { reuse(); return 1 } }).join()";
    assert_kept("flat", source, "a,b");
}

#[test]
fn intrinsics_stay_alive_when_the_page_drops_every_path_to_them() {
    let mut engine = engine();
    let source = "globalThis.values = Set.prototype.values;
        globalThis.any = Promise.any.bind(Promise);
        delete Set.prototype[Symbol.iterator];
        for (const name of ['Set', 'AggregateError', 'Iterator', 'Map']) {
            const ctor = globalThis[name];
            if (!ctor) continue;
            for (const key of Reflect.ownKeys(ctor.prototype)) {
                Reflect.deleteProperty(ctor.prototype, key);
            }
            Reflect.deleteProperty(ctor, 'prototype');
            delete globalThis[name];
        }
        full(); 0";
    run(&mut engine, source);
    let vm = &engine.realm_mut().vm;
    let intrinsics = &vm.intrinsics;
    let ids = [
        ("set iterator proto", intrinsics.set_iterator.proto),
        ("map iterator proto", intrinsics.map_iterator.proto),
        ("array iterator proto", intrinsics.array_iterator.proto),
        ("generator proto", intrinsics.generator.proto),
        ("iterator self", intrinsics.iterator_self),
        ("map entries", intrinsics.map_entries),
        (
            "aggregate error proto",
            intrinsics.promise.aggregate_error_proto,
        ),
        ("promise then", intrinsics.promise.then),
        ("error ctor", intrinsics.error_ctor),
    ];
    let freed: Vec<_> = ids
        .into_iter()
        .filter(|(_, id)| id.is_some_and(|id| !vm.heap.is_live(id)))
        .map(|(name, _)| name)
        .collect();
    assert!(freed.is_empty(), "freed: {freed:?}");
}

#[test]
fn builtin_prototype_properties_cannot_be_deleted() {
    let mut engine = engine();
    let source = "Object.getOwnPropertyNames(globalThis).filter((name) => {
        const value = globalThis[name];
        if (typeof value !== 'function' || !/^[A-Z]/.test(name)) return false;
        const found = Object.getOwnPropertyDescriptor(value, 'prototype');
        return found && (found.configurable || found.writable);
    }).join()";
    assert_eq!(run(&mut engine, source), "");
}

#[test]
fn a_descriptor_keeps_its_value_while_its_other_fields_are_read() {
    let desc = "const desc = {
        get value() { return { tag: 'kept' } },
        get writable() { reuse(); return true },
    };";
    for define in [
        "Object.defineProperty({}, 'a', desc)",
        "Object.defineProperties({}, { a: desc })",
        "(() => { const o = {}; Reflect.defineProperty(o, 'a', desc); return o })()",
        "Object.defineProperty(new Proxy({}, {}), 'a', desc)",
    ] {
        assert_kept(define, &format!("{desc} return {define}.a.tag"), "kept");
    }
}

#[test]
fn proxy_own_keys_keep_their_keys_across_descriptor_traps() {
    let source = r#"
        const word = (n) => String.fromCharCode(97 + n) + String.fromCharCode(122 - n);
        const p = new Proxy({}, {
            ownKeys() { return [word(0), word(1), word(2)]; },
            getOwnPropertyDescriptor() {
                reuse();
                return { enumerable: true, configurable: true, value: 1 };
            },
        });
        return Object.keys(p).join();
    "#;
    assert_kept("proxy own keys", source, "az,by,cx");
}

#[test]
fn object_assign_keeps_proxy_keys_while_getters_run() {
    let source = r#"
        const word = (n) => String.fromCharCode(97 + n) + String.fromCharCode(122 - n);
        const p = new Proxy({}, {
            ownKeys() { return [word(0), word(1)]; },
            getOwnPropertyDescriptor() { return { enumerable: true, configurable: true }; },
            get(t, k) { if (k === 'az') reuse(); return k; },
        });
        const out = Object.assign({}, p);
        return out.az + ',' + out.by;
    "#;
    assert_kept("assign proxy keys", source, "az,by");
}

#[test]
fn proxy_key_enumeration_restores_the_root_stack() {
    let mut engine = engine();
    let success = r#"
        const p = new Proxy({}, {
            ownKeys() { return ['ab', 'cd']; },
            getOwnPropertyDescriptor() { return { enumerable: true, configurable: true }; },
        });
        Object.keys(p).join();
    "#;
    let before = root_len(&mut engine);
    assert_eq!(run(&mut engine, success), "ab,cd");
    assert_eq!(root_len(&mut engine), before);
    let failing = r#"
        const failing = new Proxy({}, {
            ownKeys() { return ['ab', 'cd']; },
            getOwnPropertyDescriptor() { throw new Error('stop'); },
        });
        try { Object.keys(failing); } catch (e) {}
        0
    "#;
    let before = root_len(&mut engine);
    run(&mut engine, failing);
    assert_eq!(root_len(&mut engine), before);
}

#[test]
fn json_stringify_keeps_keys_while_getters_run() {
    let proxy = r#"
        const word = (n) => String.fromCharCode(97 + n) + String.fromCharCode(122 - n);
        const p = new Proxy({}, {
            ownKeys() { return [word(0), word(1), word(2)]; },
            getOwnPropertyDescriptor() { return { enumerable: true, configurable: true, value: 1 }; },
            get(t, k) { if (k === 'az') reuse(); return k; },
        });
        return JSON.stringify(p);
    "#;
    assert_kept(
        "stringify proxy",
        proxy,
        r#"{"az":"az","by":"by","cx":"cx"}"#,
    );
    let object = r#"
        const key = (n) => String.fromCharCode(97 + n) + String.fromCharCode(122 - n);
        const o = {};
        Object.defineProperty(o, key(0), { enumerable: true, get() { reuse(); return 1; } });
        Object.defineProperty(o, key(1), { enumerable: true, get() { reuse(); return 2; } });
        return JSON.stringify(o);
    "#;
    assert_kept("stringify object", object, r#"{"az":1,"by":2}"#);
}

#[test]
fn concat_keeps_stored_values_while_later_getters_run() {
    let source = r#"
        const first = {
            [Symbol.isConcatSpreadable]: true,
            length: 1,
            get 0() { return { tag: 'kept' }; },
        };
        const second = {
            [Symbol.isConcatSpreadable]: true,
            length: 1,
            get 0() { reuse(); return 0; },
        };
        const out = [].concat(first, second);
        return out[0].tag + ',' + out[1];
    "#;
    assert_kept("concat", source, "kept,0");
}

#[test]
fn map_constructor_keeps_its_set_method_while_the_iterable_runs() {
    let source = r#"
        const originalSet = Map.prototype.set;
        Object.defineProperty(Map.prototype, 'set', {
            configurable: true,
            get() {
                const tag = 'adder';
                return function (key, value) {
                    reuse();
                    if (tag !== 'adder') throw new Error('bad');
                    return originalSet.call(this, key, value);
                };
            },
        });
        const entries = [['aa', 1], ['bb', 2]];
        const iterable = { [Symbol.iterator]() {
            let index = 0;
            return {
                get next() {
                    return () => {
                        reuse();
                        return index < entries.length
                            ? { value: entries[index++], done: false }
                            : { done: true };
                    };
                },
            };
        } };
        const map = new Map(iterable);
        return map.get('aa') + ',' + map.get('bb');
    "#;
    assert_kept("Map", source, "1,2");
}

#[test]
fn set_constructor_keeps_its_add_method_while_the_iterable_runs() {
    let source = r#"
        const originalAdd = Set.prototype.add;
        Object.defineProperty(Set.prototype, 'add', {
            configurable: true,
            get() {
                const tag = 'adder';
                return function (value) {
                    reuse();
                    if (tag !== 'adder') throw new Error('bad');
                    return originalAdd.call(this, value);
                };
            },
        });
        const items = ['aa', 'bb'];
        const iterable = { [Symbol.iterator]() {
            let index = 0;
            return {
                get next() {
                    return () => {
                        reuse();
                        return index < items.length
                            ? { value: items[index++], done: false }
                            : { done: true };
                    };
                },
            };
        } };
        const set = new Set(iterable);
        return [...set].join();
    "#;
    assert_kept("Set", source, "aa,bb");
}

#[test]
fn weak_map_constructor_keeps_its_set_method_while_the_iterable_runs() {
    let source = r#"
        const originalSet = WeakMap.prototype.set;
        Object.defineProperty(WeakMap.prototype, 'set', {
            configurable: true,
            get() {
                const tag = 'adder';
                return function (key, value) {
                    reuse();
                    if (tag !== 'adder') throw new Error('bad');
                    return originalSet.call(this, key, value);
                };
            },
        });
        const first = {};
        const second = {};
        const entries = [[first, { tag: 'a' }], [second, { tag: 'b' }]];
        const iterable = { [Symbol.iterator]() {
            let index = 0;
            return {
                get next() {
                    return () => {
                        reuse();
                        return index < entries.length
                            ? { value: entries[index++], done: false }
                            : { done: true };
                    };
                },
            };
        } };
        const map = new WeakMap(iterable);
        return map.get(first).tag + map.get(second).tag;
    "#;
    assert_kept("WeakMap", source, "ab");
}

#[test]
fn weak_set_constructor_keeps_its_add_method_while_the_iterable_runs() {
    let source = r#"
        const originalAdd = WeakSet.prototype.add;
        Object.defineProperty(WeakSet.prototype, 'add', {
            configurable: true,
            get() {
                const tag = 'adder';
                return function (value) {
                    reuse();
                    if (tag !== 'adder') throw new Error('bad');
                    return originalAdd.call(this, value);
                };
            },
        });
        const first = {};
        const second = {};
        const items = [first, second];
        const iterable = { [Symbol.iterator]() {
            let index = 0;
            return {
                get next() {
                    return () => {
                        reuse();
                        return index < items.length
                            ? { value: items[index++], done: false }
                            : { done: true };
                    };
                },
            };
        } };
        const set = new WeakSet(iterable);
        return set.has(first) + ',' + set.has(second);
    "#;
    assert_kept("WeakSet", source, "true,true");
}

#[test]
fn execute_chunk_restores_roots_when_it_cannot_push_a_frame() {
    let mut engine = engine();
    let vm = &mut engine.realm_mut().vm;
    let chunk = vm.compile_script_deferred("0", None).expect("compile");
    let closure = vm
        .alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY)
        .as_object()
        .expect("closure");
    let frame = CallFrame {
        chunk,
        closure,
        pc: 0,
        reg_base: 0,
        ret_dst: 0,
        argc: 0,
        flags: 0,
        cold_idx: u16::MAX,
        reg_end: 0,
        upvals_len: 0,
        upvals: 0,
        body: 0,
    };
    vm.frames.resize(MAX_CALL_DEPTH, frame);
    let before = vm.heap.roots.len();
    let error = vm
        .execute_chunk(chunk, Value::UNDEFINED, &[], &mut DefaultHost)
        .expect_err("depth limit");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(vm.heap.roots.len(), before);
}

#[test]
fn a_thrown_trap_restores_the_root_stack() {
    let mut engine = engine();
    let before = root_len(&mut engine);
    let source = r#"
        const p = new Proxy({}, {
            ownKeys() { throw new Error('stop'); },
            getPrototypeOf() { throw new Error('stop'); },
        });
        try { Object.keys(p); } catch (e) {}
        try { Object.prototype.isPrototypeOf.call({}, p); } catch (e) {}
        try { Object.prototype.__lookupGetter__.call(p, 'tag'); } catch (e) {}
        0
    "#;
    run(&mut engine, source);
    assert_eq!(root_len(&mut engine), before);
}

#[test]
fn prototype_walks_restore_the_root_stack() {
    let mut engine = engine();
    let before = root_len(&mut engine);
    let source = r#"(() => {
        const leaf = { tag: 'leaf' };
        const seen = [];
        let current = leaf;
        for (let i = 0; i < 12; i++) {
            current = Object.create(current);
            seen.push(current);
        }
        const chain = current;
        const proxy = new Proxy(chain, {
            getPrototypeOf() { throw new Error('stop'); },
        });
        let threw = false;
        try { Object.prototype.isPrototypeOf.call(seen[0], proxy); } catch (e) { threw = true; }
        try { Object.prototype.__lookupGetter__.call(proxy, 'tag'); } catch (e) { threw = true; }
        const getter = Object.prototype.__lookupGetter__.call(chain, 'tag');
        const found = Object.prototype.isPrototypeOf.call(seen[0], chain);
        return threw && getter === undefined && found;
    })()"#;
    assert_eq!(run(&mut engine, source), "true");
    assert_eq!(root_len(&mut engine), before);
}
