// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builtins hold values in Rust locals while page code runs. Each case collects inside that
//! page code, then allocates, so a value that nothing roots is freed and its cell used again.

use super::young_tests::{engine, run};
use crate::atom::Atom;
use crate::heap::SlabClass;
use crate::host::{HostHandle, HostHooks};
use crate::value::{ShapeId, Value};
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
fn a_native_callback_keeps_its_arguments_while_it_converts_its_receiver() {
    let source = "const list = [['nee', 'dle'].join('')];
        const receiver = { toString() { list.length = 0; reuse();
            const junk = []; for (let i = 0; i < 256; i++) junk.push('c' + i);
            return 'needle in hay'; } };
        return list.some(String.prototype.startsWith, receiver)";
    assert_kept("some", source, "true");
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

#[test]
fn instanceof_keeps_the_prototype_from_an_accessor_while_traps_run() {
    let source = "const F = Object.defineProperty(() => {}, 'prototype', { get() { return {}; } }); \
        let steps = 0; const next = () => new Proxy({}, { getPrototypeOf() { \
        if (steps++ === 0) full(); if (steps > 1500) return null; \
        const link = {}; Object.setPrototypeOf(link, next()); return link; } }); \
        const value = Object.create(next()); return value instanceof F;";
    assert_kept("instanceof", source, "false");
}

struct HostConstructor {
    target: Value,
    proxy: Value,
    prototype: Option<crate::value::ObjectId>,
}

impl HostHooks<Vm> for HostConstructor {
    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        let target = self.target;
        let value = crate::vm::property::get_property(vm, self, target, key)?;
        self.prototype = value.as_object();
        Ok(value)
    }

    fn host_get_proto(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
    ) -> Result<Option<crate::value::ObjectId>, JsError> {
        let proxy = self.proxy;
        let id = proxy.as_object().expect("proxy");
        let result = crate::builtins::proxy::proxy_get_prototype_of(vm, self, id);
        if let Some(proto) = self.prototype {
            assert!(vm.heap.is_live(proto), "prototype collected during walk");
        }
        result
    }
}

#[test]
fn instanceof_keeps_the_prototype_of_a_host_constructor_while_traps_run() {
    let mut engine = engine();
    let vm = &mut engine.realm_mut().vm;
    let target = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    vm.root_temp(target);
    let ctor = vm.alloc_host_object(HostHandle::new(71), true);
    vm.root_temp(ctor);
    let left = vm.alloc_host_object(HostHandle::new(72), false);
    vm.root_temp(left);
    let target_atom = vm.atoms.intern("hostTarget");
    vm.declare_global(target_atom, target, true);
    let ctor_atom = vm.atoms.intern("HostCtor");
    vm.declare_global(ctor_atom, ctor, true);
    let left_atom = vm.atoms.intern("hostLeft");
    vm.declare_global(left_atom, left, true);
    let mut host = HostConstructor {
        target,
        proxy: Value::UNDEFINED,
        prototype: None,
    };
    let proxy_source = "new Proxy({}, { getPrototypeOf() { \
        const junk = []; for (let i = 0; i < 64; i++) junk.push({}); full(); return null; } })";
    let proxy = vm.eval_source(proxy_source, &mut host).expect("proxy");
    vm.root_temp(proxy);
    host.proxy = proxy;
    let source = "Object.defineProperty(hostTarget, 'prototype', { get() { return {}; } }); \
        hostLeft instanceof HostCtor";
    let result = vm.eval_source(source, &mut host).expect("instanceof");
    assert_eq!(result.as_bool(), Some(false));
}

#[test]
fn iterator_protocol_keeps_results_while_getters_run() {
    let step_getter = r#"
        const it = {
            [Symbol.iterator]() {
                return {
                    next() {
                        return {
                            get done() { reuse(); return false; },
                            value: "o" + "k",
                        };
                    },
                };
            },
        };
        let result;
        for (const x of it) { result = x; break; }
        return result;
    "#;
    assert_kept("protocol done getter", step_getter, "ok");

    let next_getter = r#"
        const it = {
            [Symbol.iterator]() {
                return {
                    get next() {
                        reuse();
                        return () => ({ done: false, value: "ok" });
                    },
                };
            },
        };
        let result;
        for (const x of it) { result = x; break; }
        return result;
    "#;
    assert_kept("iterator next getter", next_getter, "ok");

    let iterable = r#"
        let count = 0;
        const it2 = {
            [Symbol.iterator]() {
                return {
                    next() {
                        if (count++ > 0) return { done: true };
                        return {
                            get done() { reuse(); return false; },
                            value: "ok",
                        };
                    },
                };
            },
        };
        return [...new Set(it2)].join();
    "#;
    assert_kept("Set iterable", iterable, "ok");

    let union = r#"
        const setLike = {
            size: 1,
            has() { return true; },
            keys() {
                let count = 0;
                return {
                    get next() {
                        reuse();
                        return () => {
                            if (count++ > 0) return { done: true };
                            return {
                                get done() { reuse(); return false; },
                                value: "ok",
                            };
                        };
                    },
                };
            },
        };
        return [...new Set([1]).union(setLike)].join();
    "#;
    assert_kept("Set union iterator", union, "1,ok");
}

#[test]
fn concat_roots_dense_values_while_a_later_argument_reads_length() {
    let source = r#"
        const a = [{ tag: "ok" }];
        const b = {
            [Symbol.isConcatSpreadable]: true,
            get length() { a[0] = null; reuse(); return 0; },
        };
        return a.concat(b)[0].tag;
    "#;
    assert_kept("concat dense spreadable", source, "ok");
    assert_eq!(
        run(&mut engine(), "[1, 2].concat([3, 4]).join()"),
        "1,2,3,4"
    );
}

#[test]
fn regexp_constructor_roots_prototype_and_source_while_converting() {
    let source = r#"
        const nt = (function () {}).bind(null);
        Object.defineProperty(nt, "prototype", {
            get() { return { tag: "proto" }; },
        });
        const re = Reflect.construct(
            RegExp,
            [
                { toString() { return "a".repeat(40); } },
                { toString() { reuse(); return "g"; } },
            ],
            nt,
        );
        const source = Object.getOwnPropertyDescriptor(RegExp.prototype, "source").get;
        return source.call(re) + "," + Object.getPrototypeOf(re).tag;
    "#;
    let expected = format!("{},proto", "a".repeat(40));
    assert_kept("regexp constructor", source, &expected);
}

#[test]
fn set_intersection_keeps_live_values_while_has_runs() {
    let source = r#"
        const s = new Set([{ tag: "ok" }]);
        const like = {
            size: 5,
            has(v) { s.clear(); v = null; reuse(); return true; },
            keys() { return [][Symbol.iterator](); },
        };
        return [...s.intersection(like)][0].tag;
    "#;
    assert_kept("set intersection live value", source, "ok");
}

#[test]
fn array_methods_keep_a_boxed_receiver_while_converting_indices() {
    let slice = r#"
        return Array.prototype.slice.call(
            "abc",
            { valueOf() { reuse(); return 0; } },
            { valueOf() { reuse(); return 2; } },
        ).join();
    "#;
    assert_kept("slice boxed receiver", slice, "a,b");
    let at = r#"
        return Array.prototype.at.call("abc", { valueOf() { reuse(); return 1; } });
    "#;
    assert_kept("at boxed receiver", at, "b");
    let includes = r#"
        return Array.prototype.includes.call(
            "abc",
            "b",
            { valueOf() { reuse(); return 1; } },
        );
    "#;
    assert_kept("includes boxed receiver", includes, "true");
}

#[test]
fn raw_json_restores_its_roots_on_every_call() {
    let mut engine = engine();
    let before = root_len(&mut engine);
    run(&mut engine, "JSON.rawJSON('1'); 0");
    let one = root_len(&mut engine);
    run(
        &mut engine,
        "for (let i = 0; i < 100; i++) JSON.rawJSON('1'); 0",
    );
    assert_eq!(root_len(&mut engine), one);
    assert_eq!(one, before);
    assert_eq!(
        run(&mut engine, "JSON.stringify(JSON.rawJSON('123'))"),
        "123"
    );
}

#[cfg(feature = "gc_zeal")]
#[test]
fn rooted_allocation_keeps_its_prototype() {
    use crate::heap::{ObjHeader, ObjectKind};
    let mut engine = engine();
    let vm = &mut engine.realm_mut().vm;
    let proto = vm
        .alloc_plain_object(SlabClass::Class1, ShapeId::EMPTY)
        .as_object()
        .expect("proto");
    assert!(vm.heap.set_inline(proto, 0, Value::from_i32(7)));
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = Some(proto);
    let child = vm.rooted_alloc_object(SlabClass::Class0, header);
    assert_ne!(child, proto);
    assert_eq!(vm.heap.header(child).proto, Some(proto));
    assert_eq!(vm.heap.get_inline(proto, 0), Some(Value::from_i32(7)));
}
#[test]
fn declare_on_window_keeps_a_dynamic_name_across_its_getter() {
    use crate::atom::Atom;
    use crate::error::JsError;
    use crate::host::{HostHandle as H, HostHooks, PropDesc};
    use crate::vm::Vm;

    type R<T> = Result<T, JsError>;
    type D = Option<PropDesc>;
    #[derive(Default)]
    struct Host {
        getter: Value,
        defined: Vec<String>,
    }
    impl HostHooks<Vm> for Host {
        fn host_get_own_prop_desc(&mut self, _: &mut Vm, _: H, _: Value) -> R<D> {
            let desc = PropDesc::accessor(self.getter, Value::UNDEFINED, true, true);
            Ok(Some(desc))
        }
        fn host_get_prop(&mut self, vm: &mut Vm, _: H, recv: Value, _: Atom) -> R<Value> {
            let getter = self.getter;
            vm.call_value(getter, recv, &[], self)
        }
        fn host_define_own_prop(&mut self, vm: &mut Vm, _: H, key: Value, d: PropDesc) -> R<bool> {
            let id = key.as_string();
            let name = id.map(|i| vm.heap.strings.to_rust_string_lossy(i));
            self.defined.push(name.unwrap_or_default());
            let kept = d.value.and_then(Value::as_string);
            let kept = kept.map(|i| vm.heap.strings.to_rust_string_lossy(i));
            assert_eq!(kept.as_deref(), Some("kept!"), "the getter's value");
            Ok(true)
        }
    }
    let mut engine = engine();
    let vm = &mut engine.realm_mut().vm;
    let window = vm.alloc_host_object(H::new(70), false);
    vm.root_temp(window);
    let global = vm.global_object.expect("global");
    let mut header = vm.heap.header(global);
    header.proto = window.as_object();
    vm.heap.set_header(global, &header);
    let mut host = Host::default();
    let source = "(function () { full(); const junk = []; for (let i = 0; i < 64; i++) \
        junk.push({ j: i }, () => i, [i], 'k'.repeat(298) + (i % 10) + (i % 7)); return 'kept' + '!'; })";
    let getter = vm.eval_source(source, &mut host).expect("getter");
    vm.root_temp(getter);
    host.getter = getter;
    let name = "v".repeat(300);
    let script = format!("var {name};");
    vm.eval_source(&script, &mut host).expect("var");
    assert_eq!(host.defined, [name], "the declared name");
}

