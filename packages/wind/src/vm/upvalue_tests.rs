// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Closures and the variables they share, while the function that declared these still runs,
//! after it returned, and while it is suspended.

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::{DefaultHost, Engine};
use crate::host::CodeStore;
use crate::value::ChunkId;

fn check(source: &str, expected: &str) {
    // The single-pass compiler rejects array spread, which selects the AST compiler.
    for prefix in ["", "[...[]]; "] {
        let source = format!("{prefix}{source}");
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, expected, "{source}");
    }
}

#[test]
fn every_level_of_a_recursion_keeps_its_own_variable() {
    check(
        "(() => {
            const kept = [];
            function walk(n) {
                let own = n;
                const add = () => ++own;
                kept.push(add);
                if (n > 0) walk(n - 1);
                add();
                return own;
            }
            const top = walk(300);
            return [top, kept[0](), kept[299](), kept[300](), kept[0]()].join();
        })()",
        "301,302,3,2,303",
    );
}

#[test]
fn closures_share_variables_captured_in_any_order() {
    check(
        "(() => {
            let a = 1, b = 2, c = 3, d = 4;
            const all = () => [a, b, c, d].join('');
            const add = [() => d++, () => a++, () => c++, () => b++];
            for (const f of add) f();
            a = 7;
            return all() + a + b + c + d;
        })()",
        "73457345",
    );
    check(
        "(() => {
            let a = 1, b = 2, c = 3, d = 4, e = 5, f = 6;
            const sum = () => a + b + c + d + e + f, none = () => 7;
            a = 10;
            return [sum(), none()].join();
        })()",
        "30,7",
    );
}

#[test]
fn a_round_of_a_loop_closes_only_its_own_variables() {
    check(
        "(() => {
            let outer = 0;
            const kept = [];
            for (let i = 0; i < 3; i++) {
                let inner = i * 10;
                kept.push(() => { outer += inner + i; inner++ });
                outer++;
            }
            for (const f of kept) f();
            kept[0]();
            return [outer, kept.length].join();
        })()",
        "37,3",
    );
}

#[test]
fn suspended_functions_find_their_variables_again() {
    check(
        "(() => {
            function* numbers() {
                let a = 1, b = 2;
                const swap = () => { const c = a; a = b; b = c };
                yield swap;
                yield a * 10 + b;
                swap();
                yield a * 10 + b;
            }
            const one = numbers(), two = numbers();
            const swap = one.next().value, other = two.next().value;
            swap();
            const seen = [one.next().value, two.next().value];
            swap(); other(); other();
            seen.push(one.next().value, two.next().value);
            return seen.join();
        })()",
        "21,12,21,21",
    );
}

#[test]
fn scopes_of_eval_and_with_stay_reachable() {
    check(
        "(() => {
            let x = 1;
            const add = eval('() => ++x');
            add();
            x += 10;
            return [add(), x].join();
        })()",
        "13,13",
    );
    check(
        "Function('o', 'with (o) { return () => x }')({ x: 5 })()",
        "5",
    );
}

#[test]
fn returning_leaves_the_last_values_in_the_closure() {
    check(
        "(() => {
            function late() { let x = 1; const read = () => x; try { return read } finally { x = 2 } }
            function mapped(a) { const read = () => a; arguments[0] = 5; return read }
            function Counter() { let count = 0; this.next = () => ++count }
            const counter = new Counter;
            return [late()(), mapped(1)(), counter.next(), counter.next()].join();
        })()",
        "2,5,1,2",
    );
}

/// Closing the variables of a function called in between used to clear the mark that sent the
/// constructor through these checks, and `new` returned an uninitialized value.
#[test]
fn a_derived_constructor_that_called_a_closure_factory_still_checks_its_result() {
    const RUN: &str = "
        const make = (x) => () => x;
        class A {}
        const run = (body) => { try { return body() } catch (error) { return error.name } };
    ";
    for (source, expected) in [
        (
            "class B extends A { constructor() { super(); make(1); return 1 } } run(() => new B)",
            "TypeError",
        ),
        (
            "class B extends A { constructor() { make(1) } } run(() => new B)",
            "ReferenceError",
        ),
        (
            "class B extends A {
                 constructor() { super(); const self = () => this; make(1); this.own = self() === this }
             }
             run(() => new B().own)",
            "true",
        ),
        (
            "class B extends A { constructor() { super(); make(1); return { other: 3 } } }
             run(() => new B().other)",
            "3",
        ),
        (
            "class B { constructor() { make(1); return 1 } } run(() => new B() instanceof B)",
            "true",
        ),
    ] {
        check(&format!("{RUN}{source}"), expected);
    }
}

#[test]
fn tail_scan_reuses_and_inserts_open_upvalues_in_order() {
    check(
        "(() => {
            function make(a, b, c, d, e) {
                const f1 = () => a + b + c + d + e;
                const f2 = () => a + c + e;
                const f3 = () => b + d;
                const f4 = () => {
                    let x = 10, y = 20;
                    const g1 = () => a + x + y;
                    const g2 = () => b + x;
                    const g3 = () => d + y;
                    x += 1; y += 2;
                    return g1() + ':' + g2() + ':' + g3();
                };
                a += 100; e += 1000;
                return [f1(), f2(), f3(), f4()].join('|');
            }
            function deep(n) {
                let v = n;
                const get = () => v;
                if (n === 0) return [get];
                const rest = deep(n - 1);
                const rev = () => v * 10;
                v += 1;
                return [get, rev, ...rest];
            }
            const d = deep(5);
            return make(1, 2, 3, 4, 5) + '||' + d.map((f) => f()).join(',');
        })()",
        "1115|1109|6|134:13:26||6,60,5,50,4,40,3,30,2,20,0",
    );
}

#[derive(Default)]
struct SyncCodeStore(Mutex<Vec<Vec<u8>>>);

impl CodeStore for SyncCodeStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.0.lock().expect("entries");
        entries.push(bytes.to_vec());
        Some(entries.len() as u32 - 1)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.0.lock().expect("entries");
        let Some(bytes) = entries.get(key as usize) else {
            return false;
        };
        let Some(slice) = bytes.get(offset..offset.saturating_add(len)) else {
            return false;
        };
        out.clear();
        out.extend_from_slice(slice);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        let mut entries = self.0.lock().expect("entries");
        if let Some(entry) = entries.get_mut(key as usize) {
            entry.clear();
        }
    }
}

#[test]
fn create_closure_restores_evicted_parent_and_child_chunks() {
    let store = Arc::new(SyncCodeStore::default());
    let mut engine = Engine::new().expect("engine");
    let shared: Arc<dyn CodeStore + Send + Sync> = store.clone();
    engine.realm_mut().vm.set_code_store(shared);
    engine
        .eval_script("function make(a, b) { let c = a + b; return () => a + b + c; }")
        .expect("setup");
    let mut evicted = 0;
    {
        let vm = &mut engine.realm_mut().vm;
        let len = vm.chunks.len() as u32;
        for raw in 1..=len {
            let id = ChunkId::new(NonZeroU32::new(raw).expect("nonzero"));
            if vm.evict_chunk(id, store.as_ref()).expect("evict") {
                evicted += 1;
            }
        }
    }
    assert!(evicted >= 2, "evicted {evicted}");
    assert_eq!(engine.eval_script("make(10, 20)()").expect("restore"), "60");

    let mut bare = Engine::new().expect("engine");
    bare.eval_script("function make(a) { return () => a; } make(1)()")
        .expect("setup");
    {
        let vm = &mut bare.realm_mut().vm;
        let len = vm.chunks.len() as u32;
        for raw in 1..=len {
            let id = ChunkId::new(NonZeroU32::new(raw).expect("nonzero"));
            vm.evict_chunk(id, store.as_ref()).expect("evict");
        }
    }
    assert!(bare.eval_script("make(7)()").is_err());
}

#[test]
fn zero_capture_closure_skips_arena_slot_and_survives_gc() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var plain = function f(a, b) { return a + b; }; \
             var prop = function g(x) { return x * 2; }; prop.tag = 9; \
             var dyn = new Function('k', 'return k + 1'); 0",
        )
        .expect("setup");
    {
        let vm = &mut engine.realm_mut().vm;
        for name in ["plain", "prop", "dyn"] {
            let atom = vm.intern(name);
            let id = vm
                .global_binding(atom)
                .expect(name)
                .value
                .as_object()
                .expect("closure");
            let header = vm.heap.header(id);
            assert_eq!(
                header.payload as u32, 0,
                "{name} should have no ClosureData"
            );
            assert!(
                crate::vm::upvalue::closure_chunk(header).is_some(),
                "{name} should keep its chunk id in payload"
            );
        }
        vm.collect_garbage(&mut DefaultHost);
        vm.collect_garbage(&mut DefaultHost);
    }
    assert_eq!(
        engine
            .eval_script(
                "[plain(3, 4), plain.length, plain.name, \
                  plain.toString().includes('a + b'), prop(5), prop.tag, \
                  dyn(8), dyn.length].join(',')"
            )
            .expect("after gc"),
        "7,2,f,true,10,9,9,1"
    );
}

#[test]
fn zero_capture_closure_promotes_for_home_with_env_and_direct_eval() {
    check(
        r#"(() => {
            const base = { tag() { return 'ok'; } };
            const sub = { __proto__: base, m() { return super.tag(); } };
            let x = 2, y = 3, f0, f2;
            with ({ z: 10 }) {
                f0 = function () { return z; };
                f2 = function () { return x + y + z; };
            }
            x = 20;
            const ev0 = eval('(function (a) { return a + 1; })');
            const ev1 = eval('(function () { return x; })');
            function* gen0() { yield 4; yield 5; }
            const g = gen0();
            const add = function (a, b) { return a + b; };
            const b = add.bind(null, 10);
            return [
                sub.m(), f0(), f2(), ev0(6), ev1(),
                g.next().value, g.next().value, b(7), b.length,
            ].join(',');
        })()"#,
        "ok,10,33,7,20,4,5,17,1",
    );
}

#[test]
fn open_for_slot_handles_out_of_order_captures_scope_close_and_generator_resume() {
    check(
        r#"(() => {
            function outer() {
                let a = 10, b = 20;
                let first, second;
                {
                    let inner = 1;
                    first = () => inner + a;
                    second = () => b + inner;
                    inner = 5;
                }
                a += 1; b += 2;
                return first() + ':' + second();
            }
            function* gen() {
                let v = 3;
                const read = () => v;
                yield read();
                v = 8;
                yield read();
            }
            const it = gen();
            return [outer(), it.next().value, it.next().value].join(',');
        })()"#,
        "16:27,3,8",
    );
}

#[test]
fn create_closure_fast_paths_cover_local_nonlocal_multi_and_home() {
    check(
        r#"(() => {
            const plain = () => 1;
            let a = 1, b = 2, c = 3, d = 4, e = 5, f = 6, g = 7;
            const one = () => a;
            const same = () => a;
            const all7 = () => a + b + c + d + e + f + g;
            const nested = () => {
                let local = 10;
                const onlyOuter = () => b;
                const mixed = () => local + c + g;
                local = 20;
                return onlyOuter() + ':' + mixed();
            };
            class Base { tag() { return 100; } }
            class Sub extends Base {
                zeroHome() { const fn = () => super.tag(); return fn(); }
                oneHome() {
                    let k = 5;
                    const fn = () => super.tag() + k;
                    k = 9;
                    return fn();
                }
            }
            const sub = new Sub();
            a = 10; g = 70;
            return [
                plain(), one(), same(), all7(), nested(), sub.zeroHome(), sub.oneHome(),
            ].join(',');
        })()"#,
        "1,10,10,100,2:93,100,109",
    );
}

#[test]
fn close_last_open_and_storing_barrier_survive_young_and_full_gc() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var prims = [], objs = [], multi = []; \
             for (let i = 0; i < 6; i++) { prims.push(() => i); } \
             for (let i = 0; i < 6; i++) { \
                 const box = { v: 'v' + i }; \
                 objs.push(() => box.v); \
             } \
             (() => { \
                 let outer = 10; \
                 const readOuter = () => outer; \
                 for (let j = 0; j < 3; j++) { \
                     let k = j * 10; \
                     multi.push(() => outer + j + k); \
                 } \
                 outer = 100; \
                 multi.push(readOuter); \
             })(); 0",
        )
        .expect("setup");
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut DefaultHost);
        assert!(vm.heap.miscounted().is_empty());
        vm.collect_garbage(&mut DefaultHost);
        assert!(vm.heap.miscounted().is_empty());
    }
    assert_eq!(
        engine
            .eval_script(
                "[prims.map(f => f()).join(''), \
                  objs.map(f => f()).join('-'), \
                  multi.map(f => f()).join(':')].join('|')"
            )
            .expect("after gc"),
        "012345|v0-v1-v2-v3-v4-v5|100:111:122:100"
    );
}

const CLOSURE_ALLOC_RUN_PASS: &str = r#"
function runPass(seed) {
    const empty = () => 42;
    let a = seed + 10;
    const arrowOne = () => a;
    let b = seed + 11;
    const fnOne = function () { return b; };
    let c = seed + 15, d = seed + 16;
    const many = () => c + d;
    const nested = () => {
        let local = 11;
        const inner = () => a + local;
        return inner();
    };
    class Base { v() { return 7; } }
    class Sub extends Base {
        zeroHome() { const fn = () => super.v(); return fn(); }
        oneHome() { let k = 5; const fn = () => super.v() + k; return fn(); }
    }
    const sub = new Sub();
    return [
        empty(), arrowOne(), fnOne(), many(), nested(),
    ].join(',')
        + '|' + sub.zeroHome()
        + '|' + sub.oneHome()
        + '|' + (Object.getPrototypeOf(async function () {}) !== Function.prototype)
        + '|' + (Object.getPrototypeOf(function* () {}) !== Function.prototype
            && (function* () {}).prototype instanceof Object)
        + '|' + (Object.getPrototypeOf(async function* () {}) !== Function.prototype)
        + '|' + typeof Object.getPrototypeOf(async function () {})
        + '|' + typeof (async function () {}).prototype
        + '|' + typeof Object.getPrototypeOf(async function () {}).prototype
        + '|' + typeof (async function* () {}).prototype;
}
"#;

#[test]
fn closure_alloc_paths_cover_spare_list_recycling_special_protos_and_gc_accounting() {
    const EXPECTED_ONE: &str =
        "42,11,12,33,22|7|12|true|true|true|object|undefined|undefined|object";
    const EXPECTED_TWO: &str =
        "42,12,13,35,23|7|12|true|true|true|object|undefined|undefined|object";
    check(
        &format!("{CLOSURE_ALLOC_RUN_PASS} runPass(1)"),
        EXPECTED_ONE,
    );
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(&format!("{CLOSURE_ALLOC_RUN_PASS} runPass(1)"))
            .expect("cold pass"),
        EXPECTED_ONE
    );
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut DefaultHost);
        assert!(vm.heap.miscounted().is_empty());
        vm.collect_garbage(&mut DefaultHost);
        assert!(vm.heap.miscounted().is_empty());
    }
    assert_eq!(
        engine.eval_script("runPass(2)").expect("hot pass"),
        EXPECTED_TWO
    );
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut DefaultHost);
        assert!(vm.heap.miscounted().is_empty());
        vm.collect_garbage(&mut DefaultHost);
        assert!(vm.heap.miscounted().is_empty());
    }
}

#[test]
fn close_last_open_handles_wide_start_and_preserves_enclosing_wide_captures() {
    let mut source = String::from("(() => {\n");
    for i in 0..262 {
        source.push_str(&format!("let v{i} = {i};\n"));
    }
    source.push_str(
        r#"
        let innerFn;
        const keepWide = () => v260;
        {
            let w = 10;
            innerFn = () => w + v260;
            w = 30;
        }
        v260 = 500;
        let sum = 0;
        const fns = [];
        for (let i = 0; i < 6; i++) {
            const f = () => i;
            sum += f();
            if (i % 2 === 0) fns.push(f);
        }
        const inner = (() => {
"#,
    );
    for i in 0..262 {
        source.push_str(&format!("let u{i} = {i};\n"));
    }
    source.push_str(
        r#"
            let innerSum = 0;
            const innerFns = [];
            for (let j = 0; j < 6; j++) {
                const g = () => j;
                innerSum += g();
                if (j % 2 === 0) innerFns.push(g);
            }
            return innerSum + '|' + innerFns.map((f) => f()).join(',');
        })();
        return [keepWide(), innerFn(), sum, fns.map((f) => f()).join(','), inner].join('|');
    })()
"#,
    );
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine.eval_script(&source).expect("wide close"),
        "500|530|15|0,2,4|15|0,2,4"
    );
    let vm = &mut engine.realm_mut().vm;
    assert!(vm.open_upvals.is_empty());
    assert_eq!(vm.open_upvals_top, 0);
}

#[test]
fn assign_unmaterialized_prototype_fast_path_and_bailouts() {
    let source = r#"(() => {
        function descStr(o, k) {
            const d = Object.getOwnPropertyDescriptor(o, k);
            const v = d.value === o
                ? "self"
                : typeof d.value === "object" && d.value !== null
                    ? "obj"
                    : String(d.value);
            return [v, d.writable, d.enumerable, d.configurable].join(":");
        }
        const custom = { tag: 99 };
        function D() {}
        D.prototype = custom;
        function multiCharName(a, b) {}
        multiCharName.prototype = custom;
        const inferred = function (a) {};
        inferred.prototype = custom;
        const anon = (0, function () {});
        anon.prototype = custom;
        function Prim() {}
        Prim.prototype = 5;
        function* Gen(a) {}
        Gen.prototype = custom;
        function ReadLenFirst(a, b, c) {}
        const lenBefore = ReadLenFirst.length;
        ReadLenFirst.prototype = custom;
        function PreProp() {}
        PreProp.x = 1;
        PreProp.prototype = custom;
        function Frozen() {}
        Object.freeze(Frozen);
        let freezeErr = "none";
        try {
            (function () { "use strict"; Frozen.prototype = custom; })();
        } catch (e) {
            freezeErr = e.name;
        }
        function NonExt() {}
        Object.preventExtensions(NonExt);
        NonExt.prototype = custom;
        class K {}
        let classErr = "none";
        try {
            (function () { "use strict"; K.prototype = custom; })();
        } catch (e) {
            classErr = e.name;
        }

        const setterLog = [];
        Object.defineProperty(Function.prototype, "prototype", {
            set(v) { setterLog.push(v); },
            configurable: true,
        });
        let regularSetOk, arrowSetVal;
        try {
            function Reg() {}
            Reg.prototype = custom;
            regularSetOk = Reg.prototype === custom;
            const arr = () => {};
            arr.prototype = 77;
            arrowSetVal = arr.prototype;
        } finally {
            delete Function.prototype.prototype;
        }

        const protoFn = function () {};
        const child = Object.create(protoFn);
        protoFn.prototype = custom;

        return [
            Object.getOwnPropertyNames(D).join(","),
            descStr(D, "length"),
            descStr(D, "name"),
            descStr(D, "prototype"),
            D.prototype === custom,
            new D().tag,
            multiCharName.length,
            multiCharName.name,
            multiCharName.prototype === custom,
            inferred.length,
            inferred.name,
            inferred.prototype === custom,
            anon.name,
            anon.prototype === custom,
            Object.getPrototypeOf(new Prim()) === Object.prototype,
            Gen.length,
            Gen.name,
            Gen.prototype === custom,
            descStr(Gen, "prototype"),
            lenBefore,
            ReadLenFirst.length,
            ReadLenFirst.prototype === custom,
            PreProp.x,
            PreProp.prototype === custom,
            freezeErr,
            NonExt.prototype === custom,
            classErr,
            regularSetOk,
            String(arrowSetVal),
            setterLog.join(","),
            child.prototype === custom,
        ].join("|");
    })()"#;
    let actual = crate::eval_fresh(source).expect("unmaterialized prototype assign");
    assert_eq!(
        actual,
        "length,name,prototype|0:false:false:true|D:false:false:true|obj:true:false:false|\
         true|99|2|multiCharName|true|1|inferred|true||true|true|1|Gen|true|\
         obj:true:false:false|3|3|true|1|true|TypeError|true|TypeError|true|undefined|77|true"
    );
}

#[test]
fn class0_closure_cells_and_adaptive_inline_promotion() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "globalThis.arrowFn = () => 1;
             globalThis.plainFn = function () { return 2; };
             globalThis.classCtor = class { m() { return 3; } };
             function makeProto() {
                 function F() {}
                 F.prototype = { tag: 7 };
                 return F;
             }
             globalThis.p1 = makeProto();
             new globalThis.p1();
             globalThis.p2 = makeProto();
             globalThis.p3 = makeProto();
             function makeReq() {
                 function r() {}
                 r.d = 11;
                 r.e = 22;
                 return r;
             }
             globalThis.r1 = makeReq();
             globalThis.r1();
             globalThis.r2 = makeReq();
             globalThis.r3 = makeReq();",
        )
        .expect("setup");
    let obj = |engine: &mut Engine, name: &str| {
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.intern(name);
        vm.global_binding(atom)
            .expect("global")
            .value
            .as_object()
            .expect("object")
    };
    let arrow = obj(&mut engine, "arrowFn");
    let plain = obj(&mut engine, "plainFn");
    let ctor = obj(&mut engine, "classCtor");
    let p1 = obj(&mut engine, "p1");
    let p3 = obj(&mut engine, "p3");
    let r1 = obj(&mut engine, "r1");
    let r3 = obj(&mut engine, "r3");
    let heap = &engine.realm().vm.heap;
    assert_eq!(heap.inline_cap(arrow), 0);
    assert_eq!(heap.outside_room(arrow), 0);
    assert_eq!(heap.inline_cap(plain), 0);
    assert_eq!(heap.outside_room(plain), 0);
    assert_eq!(heap.inline_cap(ctor), 4);
    assert_eq!(heap.inline_cap(p1), 0);
    assert!(heap.outside_room(p1) >= 3);
    assert_eq!(heap.inline_cap(p3), 4);
    assert_eq!(heap.outside_room(p3), 0);
    assert_eq!(heap.inline_cap(r1), 0);
    assert!(heap.outside_room(r1) >= 2);
    assert_eq!(heap.inline_cap(r3), 4);
    assert_eq!(heap.outside_room(r3), 0);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let out = engine
        .eval_script(
            "[new p1().tag, new p1() instanceof p1, p1.name,
              new p3().tag, new p3() instanceof p3, p3.name,
              r1.d + r1.e, r3.d + r3.e].join('|')",
        )
        .expect("after gc");
    assert_eq!(out, "7|true|F|7|true|F|33|33");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn class0_es5_ctor_cache_and_instanceof_with_overflow_prototype() {
    let mut engine = Engine::new().expect("engine");
    let out = engine
        .eval_script(
            "function Foo(v) { this.v = v; }
             globalThis.FooRef = Foo;
             Foo.prototype.kind = 'ok';
             var last;
             for (var i = 0; i < 20; i++) {
                 last = new Foo(i);
                 if (last.v !== i || last.kind !== 'ok' || !(last instanceof Foo)) {
                     throw new Error('bad ' + i);
                 }
             }
             Foo.prototype = { kind: 'swap' };
             var o2 = new Foo(99);
             var r1 = [o2.v, o2.kind, o2 instanceof Foo, last instanceof Foo,
                       null instanceof Foo, 42 instanceof Foo].join(':');
             Foo.prototype = 123;
             var o3 = new Foo(5);
             var err = 'none';
             try { o3 instanceof Foo; } catch (e) { err = e.name; }
             r1 + '|' + (Object.getPrototypeOf(o3) === Object.prototype) + '|' + err",
        )
        .expect("es5 ctor overflow");
    assert_eq!(out, "99:swap:true:false:false:false|true|TypeError");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("FooRef");
    let foo = vm
        .global_binding(atom)
        .expect("FooRef")
        .value
        .as_object()
        .expect("Foo object");
    assert_eq!(vm.heap.inline_cap(foo), 0);
    assert!(vm.heap.outside_room(foo) >= 3);
    vm.collect_garbage(&mut DefaultHost);
    assert!(vm.heap.miscounted().is_empty());
}

#[test]
fn close_scope_preserves_wide_outer_upvalues_across_blocks_loops_eval_and_throws() {
    let mut source = String::from("(() => {\n");
    for i in 0..180 {
        source.push_str(&format!("let v{i} = {i};\n"));
    }
    source.push_str("const keep = [");
    for i in 0..180 {
        if i > 0 {
            source.push(',');
        }
        source.push_str(&format!("() => v{i}"));
    }
    source.push_str(
        r#"];
        class C { static self() { return C; } static outer() { return v0 + v175; } }
        class D { static outer() { return v1 + v176; } }
        let f1, f2;
        {
            let inner = 10;
            f1 = () => inner + v177;
            f2 = () => v2 + inner;
            inner = 25;
        }
        const loops = [];
        for (let i = 0; i < 4; i++) {
            loops.push(() => i * 10 + v178);
        }
        let fromTry;
        try {
            {
                let a = 7;
                {
                    let b = 9;
                    fromTry = () => a + b + v179;
                    a = 17;
                    throw 1;
                }
            }
        } catch (_) {}
        let fromEval;
        {
            let ev = 33;
            fromEval = eval('() => ev + v174');
            ev = 44;
        }
        v0 = 1000; v1 = 1001; v2 = 1002;
        v174 = 2004; v175 = 2005; v176 = 2006; v177 = 2007; v178 = 2008; v179 = 2009;
        return [
            C.self() === C, C.outer(), D.outer(), f1(), f2(),
            loops.map(f => f()).join(','), fromTry(), fromEval(),
            keep[0]() + keep[179](),
        ].join('|');
    })()"#,
    );
    check(
        &source,
        "true|3005|3007|2032|1027|2008,2018,2028,2038|2035|2048|3009",
    );
}

#[test]
fn close_scope_in_wide_generator_survives_suspend_resume() {
    let mut source = String::from("(() => {\nfunction* gen() {\n");
    for i in 0..175 {
        source.push_str(&format!("let g{i} = {i};\n"));
    }
    source.push_str("const keep = [");
    for i in 0..175 {
        if i > 0 {
            source.push(',');
        }
        source.push_str(&format!("() => g{i}"));
    }
    source.push_str(
        r#"];
        const fns = [];
        for (let k = 0; k < 3; k++) {
            let blk = k + 1;
            fns.push(() => k * 100 + blk + g174);
            yield fns[k]();
            blk += 10;
            g174 += 1;
        }
        yield fns.map(f => f()).join(',') + ':' + (keep[0]() + keep[174]());
    }
    function stepDeep(it, depth) {
        return depth > 0 ? stepDeep(it, depth - 1) : it.next().value;
    }
    const it = gen();
    return [it.next().value, stepDeep(it, 3), stepDeep(it, 6), it.next().value].join('|');
    })()"#,
    );
    check(&source, "175|277|379|188,289,390:177");
}

#[test]
fn scope_close_rest_invariants_for_mixed_fast_wide_and_out_of_order_slots() {
    use crate::value::Value;
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    vm.regs.clear();
    for slot in 0..400i32 {
        vm.regs.push(Value::from_i32(slot * 10));
    }
    let u_caller = super::capture_upvalue(vm, 2);
    let u_outer_fast = super::capture_upvalue(vm, 12);
    let u_outer_wide1 = super::capture_upvalue(vm, 270);
    let u_outer_wide2 = super::capture_upvalue(vm, 280);

    super::close_scope_upvalues(vm, 10, 5, 290);
    assert_eq!(vm.open_upvals.len(), 4);
    assert_eq!(vm.open_upvals_top, 281);

    let u_inner_fast = super::capture_upvalue(vm, 20);
    let u_inner_wide = super::capture_upvalue(vm, 305);
    let u_outer_fast2 = super::capture_upvalue(vm, 13);
    let u_outer_wide3 = super::capture_upvalue(vm, 275);
    vm.regs[20] = Value::from_i32(201);
    vm.regs[305] = Value::from_i32(3051);
    vm.regs[13] = Value::from_i32(131);
    vm.regs[275] = Value::from_i32(2751);

    super::close_scope_upvalues(vm, 10, 5, 290);
    vm.regs[20] = Value::from_i32(-1);
    vm.regs[305] = Value::from_i32(-1);
    vm.regs[2] = Value::from_i32(29);
    vm.regs[12] = Value::from_i32(129);
    vm.regs[13] = Value::from_i32(139);
    vm.regs[270] = Value::from_i32(2709);
    vm.regs[275] = Value::from_i32(2759);
    vm.regs[280] = Value::from_i32(2809);

    assert_eq!(super::read_cell(vm, u_inner_fast), Value::from_i32(201));
    assert_eq!(super::read_cell(vm, u_inner_wide), Value::from_i32(3051));
    assert_eq!(super::read_cell(vm, u_caller), Value::from_i32(29));
    assert_eq!(super::read_cell(vm, u_outer_fast), Value::from_i32(129));
    assert_eq!(super::read_cell(vm, u_outer_fast2), Value::from_i32(139));
    assert_eq!(super::read_cell(vm, u_outer_wide1), Value::from_i32(2709));
    assert_eq!(super::read_cell(vm, u_outer_wide2), Value::from_i32(2809));
    assert_eq!(super::read_cell(vm, u_outer_wide3), Value::from_i32(2759));
    assert_eq!(vm.open_upvals.len(), 6);
    assert_eq!(vm.open_upvals_top, 281);
    assert!(vm.open_for_slot[20].is_none());
    assert!(vm.open_for_slot[305].is_none());
    assert_eq!(vm.open_for_slot[13], Some(u_outer_fast2));
    assert_eq!(vm.open_for_slot[275], Some(u_outer_wide3));
    let mut prefix = 0u32;
    for entry in &vm.open_upvals {
        prefix = prefix.max(entry.slot + 1);
        assert_eq!(entry.max_top, prefix);
    }

    super::close_scope_upvalues(vm, 10, 3, 0);
    for slot in [13usize, 270, 275, 280] {
        vm.regs[slot] = Value::from_i32(-1);
    }
    vm.regs[2] = Value::from_i32(30);
    vm.regs[12] = Value::from_i32(130);
    assert_eq!(vm.open_upvals.len(), 2);
    assert_eq!(vm.open_upvals_top, 13);
    assert_eq!(super::read_cell(vm, u_caller), Value::from_i32(30));
    assert_eq!(super::read_cell(vm, u_outer_fast), Value::from_i32(130));
    assert_eq!(super::read_cell(vm, u_outer_fast2), Value::from_i32(139));
    assert_eq!(super::read_cell(vm, u_outer_wide1), Value::from_i32(2709));
    assert_eq!(super::read_cell(vm, u_outer_wide2), Value::from_i32(2809));
    assert_eq!(super::read_cell(vm, u_outer_wide3), Value::from_i32(2759));

    super::close_upvalues(vm, 0);
    assert!(vm.open_upvals.is_empty());
    assert_eq!(vm.open_upvals_top, 0);
}

#[test]
fn anonymous_classes_close_captured_locals() {
    check(
        "function make(x) { const C = class { m() { return x; } }; return C; }
         [new (make(42))().m(), (() => { const kept = [];
         for (let i = 0; i < 4; i++) kept.push(make(i * 10));
         return kept.map((C) => new C().m()).join(','); })()].join('|')",
        "42|0,10,20,30",
    );
}
