// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builtins hold values in Rust locals while page code runs. Each case collects inside that
//! page code, then allocates, so a value that nothing roots is freed and its cell used again.

use super::young_tests::{engine, run};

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
