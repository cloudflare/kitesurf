// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A cache that never fills still returns the right value, so only a count reveals it.
//! Each source below isolates one reason why a site used to leave the fast path.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
#[cfg(not(feature = "gc_zeal"))]
use alloc::vec;

use crate::Engine;
use crate::counters::{Event, total};

mod accessors;
mod clean_add;
mod code_epoch_wrap;
mod invalidation;
mod mega_write;
mod missing;
mod outside;
mod proto_epoch_wrap;
mod proto_method;
mod receivers;
mod wide;

#[derive(Debug, PartialEq, Eq)]
struct SlowPaths {
    reads: u32,
    writes: u32,
    calls: u32,
}

const NONE: SlowPaths = SlowPaths {
    reads: 0,
    writes: 0,
    calls: 0,
};

fn run(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

/// Counts what leaves the fast path while `body` runs ten times. The caches fill during an
/// earlier call, which is not counted.
fn slow_paths(engine: &mut Engine, setup: &str, body: &str) -> SlowPaths {
    run(engine, setup);
    let spin = format!("function spin(n) {{ for (let i = 0; i < n; i++) {{ {body} }} }} spin(3)");
    run(engine, &spin);
    let read = || [Event::ReadMiss, Event::WriteMiss, Event::SlowCall].map(total);
    let before = read();
    run(engine, "spin(10)");
    let after = read();
    SlowPaths {
        reads: after[0] - before[0],
        writes: after[1] - before[1],
        calls: after[2] - before[2],
    }
}

fn assert_fast(setup: &str, body: &str) {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(slow_paths(&mut engine, setup, body), NONE, "{setup} {body}");
}

fn pic_tables(engine: &Engine) -> usize {
    let chunks = &engine.realm().vm.chunks;
    (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .filter_map(|raw| chunks.get(crate::value::ChunkId::new(raw)))
        .filter_map(|entry| entry.as_resident())
        .map(|body| body.pics.len())
        .sum()
}

#[test]
fn methods_of_an_assigned_prototype_stay_fast() {
    assert_fast(
        "function A() { this.v = 1 } \
         A.prototype = { scale: 2, m() { return this.v * this.scale } }; \
         var a = new A(), b = Object.create({ m() { return 1 } });",
        "a.m(); b.m(); a.scale",
    );
}

#[test]
fn methods_further_up_the_chain_stay_fast() {
    let setup = "function inherit(C, P) { function T() {} T.prototype = P.prototype; \
         C.prototype = new T() } \
         function Base() {} Base.prototype.m = function () { return 1 }; \
         function Mid() {} inherit(Mid, Base); Mid.prototype.n = function () { return this.m() }; \
         function Leaf() {} inherit(Leaf, Mid); Leaf.prototype.l = function () {}; \
         class A { m() { return 1 } } class B extends A { n() {} } class C extends B { l() {} } \
         var leaf = new Leaf(), c = new C();";
    assert_fast(setup, "leaf.m(); leaf.n(); leaf.l(); c.m(); c.n(); c.l()");
}

#[test]
fn one_shape_with_many_prototypes_stays_fast() {
    let setup = "var all = []; \
         function make() { return function (a) { this.init(a) } } \
         for (let i = 0; i < 14; i++) { const C = make(); \
             C.prototype = { tag: i, init(a) { this.a = a; return this.tag } }; all.push(C) }";
    assert_fast(setup, "for (let j = 0; j < all.length; j++) new all[j](j)");
}

#[test]
fn builtins_stored_as_dictionaries_stay_fast() {
    assert_fast(
        "var list = [1, 2], gone = { get a() { return 1 }, b: 2, m() { return this.b } }; \
         delete gone.a; \
         const named = function () { return 1 };",
        "Math.sqrt(4); Math.PI; list.indexOf(2); gone.b; gone.m(); gone.hasOwnProperty('b'); \
         named.call(null); named.prototype",
    );
}

#[test]
fn a_site_with_more_shapes_than_its_table_stays_fast() {
    let setup = "var objects = [], proto = { m() { return 1 } }; \
         for (let i = 0; i < 12; i++) { const o = Object.create(proto); \
             for (let j = 0; j < i; j++) o['k' + i + '_' + j] = j; \
             o.own = i; objects.push(o) }";
    let body = "for (let j = 0; j < objects.length; j++) { objects[j].own; objects[j].m() }";
    let mut engine = Engine::new().expect("engine");
    assert_eq!(slow_paths(&mut engine, setup, body), NONE);
    let tables = pic_tables(&engine);
    run(&mut engine, "spin(50)");
    assert_eq!(pic_tables(&engine), tables);
}

#[test]
fn a_property_read_before_it_is_written_stays_fast() {
    assert_fast(
        "var o = { state: 0, count: 0 };",
        "o.state = o.state | 1; o.count++; o.count += 2",
    );
}

#[test]
fn a_default_read_before_it_is_shadowed_stays_fast() {
    assert_fast(
        "function Lazy() {} Lazy.prototype.value = null; function Slot() { this.kept = null }",
        "const lazy = new Lazy(); if (lazy.value === null) lazy.value = 1; lazy.value",
    );
}

#[test]
fn one_shape_with_several_inline_capacities_stays_fast() {
    assert_fast(
        "var objects = [{ p: 1, q: 2 }, { ...{ p: 1, q: 2 } }, Object.assign({}, { p: 1, q: 2 }), \
         JSON.parse('{\"p\":1,\"q\":2}'), new (class { p = 1; q = 2 })];",
        "for (let j = 0; j < objects.length; j++) { objects[j].p; objects[j].q }",
    );
}

#[test]
fn a_collection_does_not_cost_a_site_its_cache() {
    let setup = "function A() {} A.prototype = { m() { return 1 } }; \
         class B { b() {} } class C extends B { c() {} } var a = new A(), c = new C(); \
         var kept = []; function churn() { for (let i = 0; i < 300; i++) kept[i % 7] = { i } }";
    let mut engine = Engine::new().expect("engine");
    let body = "a.m(); c.b(); c.c(); kept.indexOf(0)";
    slow_paths(&mut engine, setup, body);
    let tables = pic_tables(&engine);
    run(&mut engine, "churn()");
    let realm = engine.realm_mut();
    let freed = realm.vm.collect_garbage(&mut crate::DefaultHost);
    assert!(freed.objects_freed > 0 || cfg!(feature = "gc_zeal"));
    let before = total(Event::ReadMiss);
    run(&mut engine, "spin(10)");
    assert_eq!(total(Event::ReadMiss), before);
    assert_eq!(pic_tables(&engine), tables);
}

/// `length` on an ordinary dictionary is an own data property, unlike the ones arrays and
/// typed arrays take from their elements.
#[test]
fn proto_shortcut_and_string_member_direct_calls_and_invalidation() {
    let mut engine = Engine::new().expect("engine");
    let source = r#"(function () {
        var m = new Map(), k = {}, wm = new WeakMap([[k, 7]]);
        var t = "hello world", arr = [10, 20, 30, 40], o = { a: 1, b: 2 };
        var acc = 0;
        for (var i = 0; i < 6; i++) {
            m.set(i % 3, i);
            acc += m.get(i % 3);
            acc += wm.get(k);
            acc += t.charCodeAt(i % 11);
            acc += arr.indexOf(30);
            acc += arr.slice(1).length;
            acc += o.hasOwnProperty("b") ? 1 : 0;
            acc += "a,b,c".split(",").length;
            acc += t.indexOf("lo");
            acc += Math.clz32(i);
        }
        var miss1 = o.hasOwnProperty({ toString() { return "a"; } });
        var miss2 = arr.slice(0, { valueOf() { return 2; } }).join(",");
        var o2 = { a: 1, b: 2 };
        Object.setPrototypeOf(o2, { hasOwnProperty() { return 42; } });
        function own(x) { return x.hasOwnProperty("a"); }
        own(o);
        var same = own(o2);
        var savedHas = Object.prototype.hasOwnProperty;
        Object.prototype.hasOwnProperty = () => false;
        var mutatedHas = o.hasOwnProperty("b");
        Object.prototype.hasOwnProperty = savedHas;
        var restoredHas = o.hasOwnProperty("b");
        var savedIndex = String.prototype.indexOf;
        String.prototype.indexOf = () => 99;
        var mutatedIndex = t.indexOf("lo");
        String.prototype.indexOf = savedIndex;
        var idx = [
            "hello world".indexOf("world"),
            "hello world".indexOf("o", 5),
            "hello world".indexOf("o", -5),
            "hello world".indexOf("o", 99),
            "hello world".indexOf("o", undefined),
            "hello world".indexOf("o", 4.9),
            "hello world".indexOf(""),
            "hello world".indexOf("z"),
            "undefined".indexOf(),
        ].join(",");
        var clz = [
            Math.clz32(0),
            Math.clz32(1),
            Math.clz32(-1),
            Math.clz32(0x80000000),
            Math.clz32(NaN),
            Math.clz32(Infinity),
            Math.clz32(-0),
            Math.clz32(4294967296),
            Math.clz32(),
            Math.clz32(null),
            Math.clz32(true),
            Math.clz32(false),
            Math.clz32({ valueOf() { return 16; } }),
        ].join(",");
        const mut = { m(x) { return x + 10; } };
        var order = mut.m({ valueOf() { mut.m = () => 99; return 1; } } % 5);
        return [
            acc, miss1, miss2, same, mutatedHas, restoredHas,
            mutatedIndex, idx, clz, order,
        ].join("|");
    })()"#;
    assert_eq!(
        run(&mut engine, source),
        "874|true|10,20|42|false|true|99|6,7,4,-1,4,4,0,-1,0|".to_owned()
            + "32,31,0,0,32,32,32,32,32,32,31,32,27|11"
    );
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        run(
            &mut engine,
            "var o = { a: 1 }, arr = [1, 2, 3, 4], m = new Map(), k = {}, \
             wm = new WeakMap([[k, 7]]), t = \"hello world\"; \
             function spinObj(n) { var s = 0; for (var i = 0; i < n; i++) { \
                 m.set(i % 3, i); \
                 s += m.get(i % 3) + wm.get(k) + getBoth(m, k) + getBoth(wm, k) + \
                     arr.indexOf(2) + (o.hasOwnProperty(\"a\") ? 1 : 0) + Math.clz32(i); \
             } return s; } \
             function spinStr(n) { var s = 0; for (var i = 0; i < n; i++) { \
                 s += t.indexOf(\"lo\"); \
             } return s; } \
             function getBoth(c, key) { return c.get(key); } \
             m.set(k, 5); getBoth(m, k); getBoth(wm, k);",
        );
        run(&mut engine, "spinObj(4); spinStr(4)");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        run(&mut engine, "spinStr(1)");
        let read_before = total(Event::ReadMiss);
        let builtin_before = total(Event::BuiltinCall);
        run(&mut engine, "spinObj(8); spinStr(8)");
        assert_eq!(total(Event::ReadMiss), read_before);
        assert_eq!(total(Event::BuiltinCall), builtin_before);
    }
}

#[test]
fn dictionary_length_stays_on_the_fast_path() {
    let cases = [
        (
            "var d = {}; for (let i = 0; i < 20; i++) d['k' + i] = i; d.length = 3;",
            "d.length; d.k0",
            "[d.length, d.k0].join()",
            "3,0",
        ),
        (
            "var a = [1, 2], s = 'abc';",
            "a.length; s.length",
            "[a.length, s.length].join()",
            "2,3",
        ),
        (
            "var a = [1, 2], t = new Uint8Array(2);",
            "a.length; t.length",
            "[a.length, t.length].join()",
            "2,2",
        ),
    ];
    for (setup, body, check, expected) in cases {
        let mut engine = Engine::new().expect("engine");
        let paths = slow_paths(&mut engine, setup, body);
        assert_eq!(run(&mut engine, check), expected, "{setup}");
        assert_eq!(paths.writes, 0, "{setup}");
        assert_eq!(paths.calls, 0, "{setup}");
        if cfg!(feature = "gc_zeal") {
            assert!(paths.reads <= 1, "{} reads: {}", setup, paths.reads);
        } else {
            assert_eq!(paths.reads, 0, "{setup}");
        }
    }
}

#[test]
fn a_site_that_alternates_between_kinds_keeps_its_cache() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var mixed = ['abc', [1, 2], 'de', [3]], sum = 0;";
    let body = "for (let j = 0; j < mixed.length; j++) sum += mixed[j].length";
    assert_eq!(slow_paths(&mut engine, setup, body), NONE);
    let tables = pic_tables(&engine);
    run(&mut engine, "spin(10)");
    assert_eq!(pic_tables(&engine), tables);
    assert_eq!(run(&mut engine, "sum"), (23 * 8).to_string());
}

#[test]
fn chained_own_property_loads_stay_fast_and_handle_misses() {
    assert_fast(
        "var d = { v: 7 }, c = { d }, b = { c }, a = { b }; \
         var p = { x: 3, y: 4 }, q = { x: 5, y: 6 };",
        "a.b.c.d.v + p.x + q.x + p.y + q.y",
    );
    let source = "(function () {
        const log = [];
        const proto = { p: 100 };
        const leaf = Object.create(proto);
        leaf.k = 7;
        Object.defineProperty(leaf, 'g', { get() { log.push('g'); return 42; } });
        const mid = { leaf, nullish: null };
        const root = { mid };
        function chain(r) { return r.mid.leaf.k; }
        function getterChain(r) { return r.mid.leaf.g; }
        function protoChain(r) { return r.mid.leaf.p; }
        function throwChain(r) { return r.mid.nullish.k; }
        for (let i = 0; i < 4; i++) { chain(root); getterChain(root); protoChain(root); }
        const alt = { mid: { leaf: { extra: 1, k: 9 } } };
        let err = '';
        try { throwChain(root); } catch (e) { err = e.name; }
        const big = { a:1,b:2,c:3,d:4,e:5,f:6,g:7,h:8,i:9,j:10,k:11,l:12,m:13 };
        const wrap = { big };
        function bigChain(w) { return w.big.m; }
        for (let i = 0; i < 4; i++) bigChain(wrap);
        return [
            chain(root),
            chain(alt),
            getterChain(root),
            log.length,
            protoChain(root),
            err,
            bigChain(wrap),
        ].join();
    })()";
    assert_eq!(
        crate::eval_fresh(source).expect("chained"),
        "7,9,42,5,100,TypeError,13"
    );
}

#[cfg(not(feature = "gc_zeal"))]
struct ForceMoveGuard;

#[cfg(not(feature = "gc_zeal"))]
impl Drop for ForceMoveGuard {
    fn drop(&mut self) {
        crate::heap::room::set_force_move_cells(false);
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn ic_fast_writes_refresh_cells_pointer_when_record_write_moves_table() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        "function setOwn(o, v) { o.a = v; } \
         function setPic(o, v) { o.a = v; } \
         function setTrans(o, v) { o.b = v; } \
         var w1 = { a: 1 }, w2 = { a: 1 }, w3 = { b: 1, a: 2 }, w4 = { c: 1 }, w5 = { a: 1 }; \
         setOwn(w1, 2); setPic(w2, 3); setPic(w3, 4); setPic(w4, 5); setTrans(w5, 6); \
         setOwn(w1, 7); setPic(w2, 8); setPic(w3, 9); setPic(w4, 10); setTrans(w5, 11); \
         var ownObj = { a: 1 }, picOwn = { b: 1, a: 2 }, picTrans = { c: 1 }, transObj = { a: 1 };",
    );
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    crate::heap::room::set_force_move_cells(true);
    let _guard = ForceMoveGuard;
    for (call, read, expected) in [
        ("setOwn(ownObj, 42)", "String(ownObj.a)", "42"),
        ("setPic(picOwn, 77)", "String(picOwn.a)", "77"),
        ("setPic(picTrans, 88)", "String(picTrans.a)", "88"),
        ("setTrans(transObj, 99)", "String(transObj.b)", "99"),
    ] {
        assert_stores_while_table_moves(&mut engine, call, read, expected);
    }
}

/// Fills the list of written objects, so that the first write to an old one moves the table.
/// The caller has turned forced moves on, and `call` has to stay on the fast path.
#[cfg(not(feature = "gc_zeal"))]
fn assert_stores_while_table_moves(engine: &mut Engine, call: &str, read: &str, expected: &str) {
    let heap = &mut engine.realm_mut().vm.heap;
    heap.written = vec![crate::value::ObjectId::from_raw(1024).expect("id"); 32_768];
    heap.reset_room_request();
    let before_ptr = heap.cells.as_ptr();
    let misses_before = total(Event::WriteMiss);
    run(engine, call);
    assert_eq!(total(Event::WriteMiss), misses_before, "{call}");
    assert_ne!(engine.realm().vm.heap.cells.as_ptr(), before_ptr, "{call}");
    assert_eq!(run(engine, read), expected, "{call}");
}

/// The receivers are young, so storing in them is no news to the collector. Only the mark that
/// the first addition below an old prototype leaves on it grows the list and moves the table.
#[cfg(not(feature = "gc_zeal"))]
#[test]
fn ic_additions_refresh_cells_pointer_when_marking_a_prototype_moves_table() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        "function setMono(o, v) { o.b = v; } \
         function setPic(o, v) { o.b = v; } \
         var warm = { z: 1 }, first = { z: 2 }, second = { z: 3 }; \
         for (let i = 0; i < 3; i++) { \
             setMono(Object.create(warm), i); \
             setPic(Object.create(warm), i); \
             setPic({ c: 1 }, i); \
         }",
    );
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    run(
        &mut engine,
        "var mono = Object.create(first), pic = Object.create(second);",
    );
    crate::heap::room::set_force_move_cells(true);
    let _guard = ForceMoveGuard;
    for (call, read, expected) in [
        ("setMono(mono, 42)", "String(mono.b)", "42"),
        ("setPic(pic, 77)", "String(pic.b)", "77"),
    ] {
        assert_stores_while_table_moves(&mut engine, call, read, expected);
    }
}

#[test]
fn object_and_function_prototypes_stay_shaped_and_see_writes() {
    let mut engine = Engine::new().expect("engine");
    let object_proto = engine
        .realm()
        .vm
        .intrinsics
        .object_proto
        .expect("object proto");
    let function_proto = engine
        .realm()
        .vm
        .intrinsics
        .function_proto
        .expect("function proto");
    assert!(engine.realm().vm.heap.shape_of(object_proto).is_dynamic());
    assert!(engine.realm().vm.heap.shape_of(function_proto).is_dynamic());
    let source = r#"(function () {
        const o = { a: 1, b: 2 };
        function h(key) { return this[key]; }
        function f() { return 11; }
        function checkHas(x) { return x.hasOwnProperty('b'); }
        function checkCall(fn) { return fn.call(null); }
        function checkApply(fn) { return fn.apply(null); }
        let warm = 0;
        for (let i = 0; i < 6; i++) {
            warm += (checkHas(o) ? 1 : 0) + h.call(o, 'b') + checkCall(f) + checkApply(f);
        }
        const origHas = Object.prototype.hasOwnProperty;
        Object.prototype.hasOwnProperty = () => false;
        const hasAfterWrite = checkHas(o);
        Object.prototype.hasOwnProperty = origHas;
        const hasAfterRestore = checkHas(o);
        const origCall = Function.prototype.call;
        Function.prototype.call = function () { return 77; };
        const callAfterWrite = checkCall(f);
        Function.prototype.call = origCall;
        const callAfterRestore = checkCall(f);
        const pd = Object.getOwnPropertyDescriptor(Object.prototype, '__proto__');
        const cd = Object.getOwnPropertyDescriptor(Function.prototype, 'caller');
        const ad = Object.getOwnPropertyDescriptor(Function.prototype, 'arguments');
        const child = {};
        child.__proto__ = { z: 5 };
        let protoErr = '';
        try { Object.prototype.__proto__ = Object.create(null); } catch (e) {
            protoErr = e.name;
        }
        function sloppy() {}
        function strictFn() { 'use strict'; }
        const sloppyCaller = sloppy.caller === null;
        let strictErr = '';
        try { strictFn.caller; } catch (e) { strictErr = e.name; }
        const box = { v: 0 };
        Object.defineProperty(Object.prototype, 'dynAcc', {
            get() { return 6; },
            set(v) { box.v = v; },
            configurable: true,
        });
        const dynRead = o.dynAcc;
        o.dynAcc = 33;
        delete Object.prototype.dynAcc;
        const hasAfterDelete = checkHas(o);
        return [
            warm, hasAfterWrite, hasAfterRestore, callAfterWrite, callAfterRestore,
            typeof pd.get, typeof pd.set, pd.enumerable, pd.configurable,
            typeof cd.get, typeof cd.set,
            typeof ad.get, typeof ad.set,
            child.z, protoErr, sloppyCaller, strictErr,
            dynRead, box.v, hasAfterDelete,
        ].join('|');
    })()"#;
    assert_eq!(
        run(&mut engine, source),
        "150|false|true|77|11|function|function|false|true|function|function|function|\
         function|5|TypeError|true|TypeError|6|33|true"
    );
}

#[test]
fn frozen_and_sealed_shaped_prototypes_keep_accessor_pairs() {
    let mut engine = Engine::new().expect("engine");
    let source = r#"(function () {
        Object.freeze(Object.prototype);
        Object.seal(Function.prototype);
        const frozen = Object.isFrozen(Object.prototype);
        const sealed = Object.isSealed(Function.prototype);
        const pd = Object.getOwnPropertyDescriptor(Object.prototype, '__proto__');
        const cd = Object.getOwnPropertyDescriptor(Function.prototype, 'caller');
        const child = {};
        child.__proto__ = { k: 4 };
        let err = '';
        try { Object.prototype.__proto__ = {}; } catch (e) { err = e.name; }
        return [
            frozen, sealed,
            typeof pd.get, typeof pd.set, pd.enumerable,
            typeof cd.get, typeof cd.set, cd.enumerable,
            child.k, err,
        ].join('|');
    })()"#;
    assert_eq!(
        run(&mut engine, source),
        "true|true|function|function|false|function|function|false|4|TypeError"
    );
    let object_proto = engine
        .realm()
        .vm
        .intrinsics
        .object_proto
        .expect("object proto");
    let function_proto = engine
        .realm()
        .vm
        .intrinsics
        .function_proto
        .expect("function proto");
    assert!(engine.realm().vm.heap.shape_of(object_proto).is_dynamic());
    assert!(engine.realm().vm.heap.shape_of(function_proto).is_dynamic());
}

#[test]
fn own_shortcut_direct_calls_gc_invalidation_and_demotion() {
    let mut engine = Engine::new().expect("engine");
    let source = r#"(() => {
        var o = {}, arr = [1, 2];
        var acc = 0;
        for (var i = 0; i < 6; i++) {
            acc += Date.now() >= 0 ? 1 : 0;
            acc += Math.floor(i + 0.7);
            acc += Object.keys(o).length;
            acc += Number.isInteger(i) ? 1 : 0;
            acc += Number.isFinite(i) ? 1 : 0;
            acc += Number.isNaN(i) ? 0 : 1;
            acc += Array.isArray(arr) ? 1 : 0;
        }
        function fl(obj, x) { return obj.floor(x); }
        var custom = { floor(x) { return x + 100; } };
        var poly = [];
        for (var j = 0; j < 8; j++) {
            poly.push(fl(Math, 2.9));
            poly.push(fl(custom, 2));
        }
        var savedFloor = Math.floor;
        Math.floor = () => 99;
        var floorMut = Math.floor(1.9);
        Math.floor = savedFloor;
        var floorRestored = Math.floor(2.9);
        var savedNow = Date.now;
        Date.now = () => 1234;
        var nowMut = Date.now();
        Date.now = savedNow;
        var nowRestored = Date.now() >= 0;
        var savedIsInteger = Number.isInteger;
        Number.isInteger = () => false;
        var intMut = Number.isInteger(1);
        Number.isInteger = savedIsInteger;
        var intRestored = Number.isInteger(1);
        var savedFiniteDesc = Object.getOwnPropertyDescriptor(Number, "isFinite");
        Object.defineProperty(Number, "isFinite", {
            configurable: true,
            get() { return () => 77; },
        });
        var finiteMut = Number.isFinite(1);
        Object.defineProperty(Number, "isFinite", savedFiniteDesc);
        var finiteRestored = Number.isFinite(1);
        return [
            acc > 0,
            poly.every((v, i) => v === (i % 2 === 0 ? 2 : 102)),
            floorMut, floorRestored, nowMut, nowRestored,
            intMut, intRestored, finiteMut, finiteRestored,
        ].join("|");
    })()"#;
    assert_eq!(
        run(&mut engine, source),
        "true|true|99|2|1234|true|false|true|77|true"
    );

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        run(
            &mut engine,
            "var M = Math; delete globalThis.Math; typeof Math"
        ),
        "undefined"
    );
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(run(&mut engine, "M.floor(3.9)"), "3");
    assert_eq!(
        run(&mut engine, "globalThis.Math = M; Math.floor(3.9)"),
        "3"
    );

    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        run(
            &mut engine,
            r#"var o = {}, arr = [1, 2];
               var custom = { floor(x) { return x + 100; } };
               function fl(obj, x) { return obj.floor(x); }
               function spinStatic(n) {
                   var s = 0;
                   for (var i = 0; i < n; i++) {
                       s += Date.now() >= 0 ? 1 : 0;
                       s += Math.floor(i + 0.7);
                       s += Object.keys(o).length;
                       s += Number.isInteger(i) ? 1 : 0;
                       s += Number.isFinite(i) ? 1 : 0;
                       s += Number.isNaN(i) ? 0 : 1;
                       s += Array.isArray(arr) ? 1 : 0;
                       s += fl(Math, 2.9) + fl(custom, 2);
                   }
                   return s;
               }"#,
        );
        run(&mut engine, "spinStatic(4)");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        let read_before = total(Event::ReadMiss);
        let builtin_before = total(Event::BuiltinCall);
        run(&mut engine, "spinStatic(8)");
        assert_eq!(total(Event::ReadMiss), read_before);
        assert_eq!(total(Event::BuiltinCall), builtin_before);
    }
}

#[test]
fn shaped_accessor_pairs_cover_reads_writes_redefines_order_integrity_and_gc() {
    let source = r#"(() => {
        "use strict";
        const sections = [];
        let out = [];
        const push = (...xs) => out.push(...xs.map(String));
        const end = () => { sections.push(out.join(':')); out = []; };
        {
            const o = {
                n: 0,
                get value() { return this.n; },
                set value(v) { this.n = v; },
                tail: 9,
            };
            o.value = 5;
            const d = Object.getOwnPropertyDescriptor(o, 'value');
            push(o.value, Object.keys(o).join(','), typeof d.get, typeof d.set,
                d.enumerable, d.configurable);
        }
        end();
        {
            const o = { a: 1, b: 2, c: 3 };
            let a = 1;
            Object.defineProperty(o, 'a', {
                get() { return a; },
                set(v) { a = v; },
                enumerable: true,
                configurable: true,
            });
            push(Object.keys(o).join(','));
            o.a = 23;
            push(o.a);
            Object.defineProperty(o, 'a', {
                get() { return a; },
                set(v) { a = v + 47; },
                enumerable: true,
                configurable: true,
            });
            o.a = 23;
            push(o.a);
            Object.defineProperty(o, 'a', {
                value: 99, writable: true, enumerable: true, configurable: true,
            });
            push(o.a);
            let pairValue = 99;
            Object.defineProperty(o, 'a', {
                get() { return pairValue; },
                set(v) { pairValue = v; },
                enumerable: true,
                configurable: true,
            });
            push(o.a);
            push(delete o.b);
            o.a = 41;
            push(o.a);
            push(o.b);
            push(Object.keys(o).join(','));
        }
        end();
        {
            let setOnly = 0;
            const so = {};
            Object.defineProperty(so, 'x', {
                set(v) { setOnly = v; },
                enumerable: true,
                configurable: true,
            });
            push(so.x);
            so.x = 13;
            push(setOnly);
            let frozenVal = 0;
            const fr = {};
            Object.defineProperty(fr, 'x', {
                get() { return frozenVal; },
                set(v) { frozenVal = v; },
                enumerable: true,
                configurable: true,
            });
            Object.freeze(fr);
            fr.x = 12;
            push(frozenVal === 12 ? 'ok' : 'bad');
            let err = '';
            try { Object.defineProperty(fr, 'x', { value: 1 }); } catch (e) { err = e.name; }
            push(err);
            let sealVal = 0;
            const sealed = {};
            Object.defineProperty(sealed, 'x', {
                get() { return sealVal; },
                set(v) { sealVal = v; },
                enumerable: true,
                configurable: true,
            });
            Object.seal(sealed);
            sealed.x = 12;
            push(sealVal);
            push(Object.isSealed(sealed));
            let neVal = 1;
            const ne = {};
            Object.defineProperty(ne, 'x', {
                get() { return neVal; },
                set(v) { neVal = v; },
                enumerable: true,
                configurable: true,
            });
            Object.preventExtensions(ne);
            push(!Object.isExtensible(ne));
            Object.defineProperty(ne, 'x', {
                get() { return 2; },
                set(v) { neVal = v; },
                enumerable: true,
                configurable: true,
            });
            push(ne.x);
        }
        end();
        {
            let tag = 't0';
            class Base {
                constructor() { this._a = 1; }
                get a() { return this._a; }
                set a(v) { this._a = v; }
                static get tag() { return tag; }
                static set tag(v) { tag = v; }
            }
            class Sub extends Base {}
            const sub = new Sub();
            sub.a = 13;
            push(sub.a);
            Base.tag = 't3';
            push(Base.tag);
            push(Sub.tag);
            push(Object.getOwnPropertyNames(Base).join(','));
        }
        end();
        {
            const ten = {};
            let sum = 0;
            for (let i = 1; i <= 10; i++) {
                let v = i;
                Object.defineProperty(ten, 'p' + i, {
                    get() { return v; },
                    set(nv) { v = nv; },
                    enumerable: true,
                    configurable: true,
                });
                sum += ten['p' + i];
            }
            push(Object.keys(ten).length);
            push(sum);
        }
        end();
        return sections.join('|');
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("shaped accessor pairs"),
        concat!(
            "5:n,value,tail:function:function:true:true|",
            "a,b,c:23:70:99:99:true:41:undefined:a,c|",
            "undefined:13:ok:TypeError:12:true:true:2|",
            "13:t3:t3:length,name,prototype,tag|10:55"
        )
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        "var ten = {}; for (let i = 1; i <= 10; i++) { let v = i;
             Object.defineProperty(ten, 'p' + i, { get() { return v },
                 set(nv) { v = nv }, enumerable: true, configurable: true }) }",
    );
    let vm = &mut engine.realm_mut().vm;
    let ten_atom = vm.atoms.intern("ten");
    let ten_id = vm
        .global_binding(ten_atom)
        .expect("ten")
        .value
        .as_object()
        .expect("ten object");
    assert!(vm.heap.shape_of(ten_id).is_dynamic());

    run(
        &mut engine,
        "var gcState = { n: 0 }, gcObj = {};
         (function () {
             const getter = function () { return gcState.n };
             const setter = function (v) { gcState.n = v };
             Object.defineProperty(gcObj, 'x', {
                 get: getter, set: setter, configurable: true });
         })();",
    );
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(run(&mut engine, "gcObj.x = 7; gcObj.x"), "7");

    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        run(
            &mut engine,
            r#"var pairObj = { n: 0, get value() { return this.n }, set value(v) { this.n = v } };
               class C { static get tag() { return 2 } }
               function warmPairs(n) {
                   let sum = 0;
                   for (let i = 0; i < n; i++) {
                       pairObj.value = i;
                       sum += pairObj.value;
                       sum += C.tag;
                   }
                   return sum;
               }
               warmPairs(4);"#,
        );
        let nested_before = total(Event::NestedRun);
        assert_eq!(run(&mut engine, "warmPairs(8)"), "44");
        assert_eq!(total(Event::NestedRun) - nested_before, 1);
    }
}

#[test]
fn set_elsewhere_overflow_pic_and_proto_assign_invalidate_caches() {
    let mut engine = Engine::new().expect("engine");
    let out = run(
        &mut engine,
        r#""use strict";
        function fillNull(o, v) { o.a = v; o.b = v + 1; return o; }
        let sum = 0;
        for (let i = 0; i < 8; i++) {
            const o = fillNull(Object.create(null), i);
            sum += o.a + o.b;
        }
        const sealed = Object.preventExtensions(Object.create(null));
        let threw = false;
        try { fillNull(sealed, 1); } catch (e) { threw = e instanceof TypeError; }
        let setLog = 0;
        const protoWithSetter = { set a(v) { setLog += v; } };
        const child = Object.create(protoWithSetter);
        fillNull(child, 5);

        function setZ(o, v) { o.z = v; }
        let picSum = 0;
        for (let i = 0; i < 8; i++) {
            const o = Object.create(null);
            if (i & 1) o.x = 1; else o.y = 2;
            setZ(o, i);
            picSum += o.z;
        }
        const frozenX = Object.create(null);
        frozenX.x = 1;
        Object.preventExtensions(frozenX);
        let picThrew = false;
        try { setZ(frozenX, 99); } catch (e) { picThrew = e instanceof TypeError; }

        const warm = { k: 0 };
        Object.assign(warm, { p: 1, q: 2 });
        const baseProto = { k: 0 };
        const inst = Object.create(baseProto);
        function readP(o) { return o.p; }
        let before = 0;
        for (let i = 0; i < 6; i++) before += readP(inst) === undefined ? 1 : 0;
        Object.assign(baseProto, { p: 42, q: 99 });
        const after = readP(inst);

        [
            sum, threw, "a" in sealed, setLog, child.b, Object.hasOwn(child, "a"),
            picSum, picThrew, "z" in frozenX, before, after,
        ].join(":");"#,
    );
    assert_eq!(out, "64:true:false:5:6:false:28:true:false:6:42");
}

#[test]
fn write_before_read_keeps_transition_cache_monomorphic() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        run(
            &mut engine,
            "function fill(n) {
                 let s = 0;
                 for (let i = 0; i < n; i++) {
                     const o = {};
                     o.a = i;
                     o.b = i;
                     o.c = i;
                     s += o.b;
                 }
                 return s;
             }
             fill(12)",
        ),
        "66",
    );
    assert_eq!(pic_tables(&engine), 0);
    assert_eq!(
        slow_paths(
            &mut engine,
            "function bump(o) { o.x = 1; o.x += 2; return o.x; }",
            "bump({ x: 0 })",
        ),
        NONE,
    );
}
