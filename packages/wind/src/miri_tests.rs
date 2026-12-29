// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Focused Miri baseline tests covering Wind's unsafe sites across x86_64 and i686.
//! Forced cell/register moves and deep runtime transitions live in `miri_tests::stress*`.

use alloc::vec;
use alloc::string::String;

use crate::atom::AtomTable;
use crate::parser::{parse_module, parse_script};
use crate::{Cold, Engine};

mod stress;
mod stress_mini;
mod stress_full;

pub(super) struct ForceMoveGuard;

impl ForceMoveGuard {
    pub(super) fn enable() -> Self {
        #[cfg(all(not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
        crate::heap::room::set_force_move_cells(true);
        Self
    }
}

impl Drop for ForceMoveGuard {
    fn drop(&mut self) {
        #[cfg(all(not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
        crate::heap::room::set_force_move_cells(false);
    }
}

pub(super) fn eval_str(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("eval failed for {source:?}: {error}"))
}

#[test]
fn miri_cold_and_parser() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(core::mem::size_of::<usize>(), 8);
    #[cfg(target_pointer_width = "32")]
    assert_eq!(core::mem::size_of::<usize>(), 4);

    // Exercise Cold<T>'s Deref, DerefMut, and ManuallyDrop::drop glue with heap allocations.
    // Two distinct inner types check both string and vector drop paths under Miri.
    let mut text = Cold::new(String::from("cold"));
    assert_eq!(text.as_str(), "cold");
    text.push_str("-drop");
    assert_eq!(text.as_str(), "cold-drop");
    drop(text);

    let mut nums = Cold::new(vec![1u64, 2, 3]);
    nums.push(4);
    assert_eq!(nums.len(), 4);
    drop(nums);

    // Exercise Parser::slice across multi-byte UTF-8, numeric arrays, preparser, and modules.
    // Every token span read goes through the unchecked UTF-8 slice helper in parser.rs.
    let scripts = [
        "const λ = 1; const nums = [1, -2, 3.5, 0, 42, -0.25]; \
         async function f(a) { return await a; }",
        "function outer(a) { function inner(b) { return a + b; } return inner(1); } outer(2);",
        "let s = `a${1 + 2}b`; let r = /ab+c/gi; const o = { a: 'café' };",
    ];
    for src in scripts {
        let mut atoms = AtomTable::new();
        parse_script(src, &mut atoms, false).expect("sloppy script");
    }
    let mut strict_atoms = AtomTable::new();
    parse_script("\"use strict\"; let x = 1; x + 2;", &mut strict_atoms, true)
        .expect("strict script");
    let mut mod_atoms = AtomTable::new();
    parse_module(
        "export const answer = 42; export default function g() { return answer; }",
        &mut mod_atoms,
    )
    .expect("module");
}

#[test]
fn miri_dispatch_arithmetic_and_jumps() {
    let _guard = ForceMoveGuard::enable();
    let mut engine = Engine::new().expect("engine");

    // Exercise main loop fetch, consecutive Mov lookahead, switch jump table, and AddWrap.
    // Keeping the trip count small covers every branch quickly under Miri interpretation.
    let got = eval_str(
        &mut engine,
        "function run(n) {
            let a = 1, b = 2, c = 3, d = 4, sum = 0;
            for (let i = 0; i < n; i++) {
                let t = a; a = b; b = c; c = d; d = t;
                switch (i & 3) {
                    case 0: sum = (sum + a) | 0; break;
                    case 1: sum = (sum + b) | 0; break;
                    case 2: sum = (sum + c) | 0; break;
                    default: sum = (sum + d) | 0; break;
                }
            }
            return sum + a;
        }
        run(8);",
    );
    assert_eq!(got, "25");

    // Exercise Pin::reg, Pin::set_reg, Pin::const_at, and active_chunk_body across frame growth.
    // Recursion deep enough to grow vm.regs forces reallocation and tests pointer refresh.
    let regs_cap_before = engine.realm().vm.regs.capacity();
    let deep = eval_str(
        &mut engine,
        "function deep(n) {
            const k0 = 'k0', k1 = 1.5, k2 = 2, k3 = 3, k4 = 4, k5 = 5, k6 = 6, k7 = 7;
            if (n <= 0) return k0.length + k1 + k2 + k3 + k4 + k5 + k6 + k7;
            return deep(n - 1) + 1;
        }
        deep(100);",
    );
    assert_eq!(deep, "130.5");
    assert!(engine.realm().vm.regs.capacity() > regs_cap_before);

    // Exercise slow-path fused compare reload when valueOf allocates objects inside a loop.
    // Sixteen iterations stay fast under Miri while still exercising the compare slow path.
    let cmp = eval_str(
        &mut engine,
        "var calls = 0, last;
        var x = { valueOf: function () {
            for (var i = 0; i < 16; i++) { last = { v: i }; }
            calls++;
            return 10;
        } };
        var loops = 0;
        while (x < 5) { loops++; }
        [loops, calls, last.v].join();",
    );
    assert_eq!(cmp, "0,1,15");

    // Exercise x86-64 from_arith_f64 under Miri so random allowed NaN signs test tag safety
    // and prove no non-preferred NaN payload enters or leaks out of float arithmetic.
    let nan = eval_str(
        &mut engine,
        "const sub = (a, b) => a - b;
        const add = (a, b) => a + b;
        const mul = (a, b) => a * b;
        const add1 = (x) => x + 1;
        const mul2 = (x) => x * 2;
        const n = sub(Infinity, Infinity);
        const n2 = add(Infinity, -Infinity);
        const n3 = mul(0, Infinity);
        const p1 = add1(n);
        const p2 = mul2(n3);
        const s = new Set([NaN, n, n2, n3, p1, p2]);
        const m = new Map([[n, 7]]);
        [
            s.size, m.get(NaN), m.get(p1),
            [1, n].includes(NaN), Object.is(NaN, n), Object.is(mul(-0.5, 0), -0),
            p1 !== p1, p2 !== p2,
        ].join('|');",
    );
    assert_eq!(nan, "1|7|7|true|true|true|true|true");
}

#[test]
fn miri_globals_and_upvalues() {
    let _guard = ForceMoveGuard::enable();
    let mut engine = Engine::new().expect("engine");

    // Exercise GetGlobalIc/SetGlobalIc -> hold_global -> GetGlobalSlot/SetGlobalSlot transitions.
    // Running bump twice checks both the rewrite iteration and subsequent cached slot iterations.
    let globals = eval_str(
        &mut engine,
        "var g = 10;
        function bump(n) {
            var s = 0;
            for (var i = 0; i < n; i++) {
                g = g + 1;
                s += g;
            }
            return s;
        }
        bump(4) + bump(4);",
    );
    assert_eq!(globals, "116");

    // Exercise fast_read_upval and fast_write_upval for both open and closed upvalue cells.
    // The inner arrow mutates while makeCounter is live and again after makeCounter returns.
    let upvals = eval_str(
        &mut engine,
        "function makeCounter(start) {
            let x = start;
            const inc = (d) => { x += d; return x; };
            const open = inc(2) + inc(3);
            return [open, inc];
        }
        const pair = makeCounter(10);
        const closed = pair[1](4) + pair[1](5);
        [pair[0], closed].join();",
    );
    assert_eq!(upvals, "27,43");
}

#[test]
fn miri_elements_and_typed_arrays() {
    let _guard = ForceMoveGuard::enable();
    let mut engine = Engine::new().expect("engine");

    // Exercise fast_get_elem_index and fast_set_elem_index on packed arrays and TypedArrays.
    // This covers both cell header loads and TypedArray payload loads in dispatch_cold.rs.
    let got = eval_str(
        &mut engine,
        "function sumArrays() {
            const ints = [1, 2, 3, 4];
            for (let i = 0; i < ints.length; i++) ints[i] = ints[i] + 10;
            ints[4] = 50;
            const floats = [1.5, 2.5, 3.5];
            floats[1] = 4.5;
            const objs = [{ v: 1 }, { v: 2 }];
            objs[2] = { v: 3 };
            const i32 = new Int32Array(4);
            const u8 = new Uint8Array(4);
            const f64 = new Float64Array(4);
            for (let i = 0; i < 4; i++) {
                i32[i] = i * 3;
                u8[i] = i + 1;
                f64[i] = i + 0.5;
            }
            return ints[0] + ints[4] + floats[1] + objs[2].v + i32[3] + u8[2] + f64[1];
        }
        sumArrays();",
    );
    assert_eq!(got, "82");
}

#[test]
fn miri_ic_monomorphic_and_pic() {
    let _guard = ForceMoveGuard::enable();
    let mut engine = Engine::new().expect("engine");

    // Exercise every vm/ic.rs fast path: own inline/overflow, proto, for-in, array length,
    // dictionary, PIC get slots 0..3, monomorphic transition set, and polymorphic PIC set.
    let got = eval_str(
        &mut engine,
        "function getOwn(o) { return o.a; }
        function setOwn(o, v) { o.a = v; }
        function addB(o, v) { o.b = v; }
        function getLen(a) { return a.length; }
        function getDict(o) { return o.x; }
        function getPic(o) { return o.k; }
        function setPic(o, v) { o.k = v; }

        var mono = { a: 1 };
        for (let i = 0; i < 4; i++) { setOwn(mono, i + 10); getOwn(mono); }

        var big = {
            p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5, p6: 6, p7: 7, p8: 8, p9: 9,
            p10: 10, p11: 11, p12: 12, p13: 13, p14: 14, p15: 15, p16: 16, p17: 17, a: 20,
        };
        function getBig(o) { return o.a; }
        function setBig(o, v) { o.a = v; }
        for (let i = 0; i < 3; i++) { setBig(big, 20 + i); getBig(big); }

        var proto = { p: 7 };
        var child = Object.create(proto);
        function getProto(o) { return o.p; }
        for (let i = 0; i < 3; i++) getProto(child);

        let forInSum = 0;
        const fi = { x: 1, y: 2, z: 3 };
        for (const k in fi) forInSum += fi[k];

        const arr = [1, 2, 3, 4, 5];
        let lenSum = 0;
        for (let i = 0; i < 3; i++) lenSum += getLen(arr);

        const dict = { tmp: 1, x: 9 };
        delete dict.tmp;
        let dictSum = 0;
        for (let i = 0; i < 3; i++) dictSum += getDict(dict);

        const p0 = { k: 1 };
        const p1 = { m: 0, k: 2 };
        const p2 = { n: 0, m: 0, k: 3 };
        const pDict = { tmp: 1, k: 4 };
        delete pDict.tmp;
        let picSum = 0;
        for (let i = 0; i < 3; i++) {
            picSum = getPic(p0) + getPic(p1) + getPic(p2) + getPic(pDict);
        }

        const t1 = { a: 1 }, t2 = { a: 2 }, t3 = { a: 3 };
        addB(t1, 1); addB(t2, 2); addB(t3, 3);

        var s0 = { k: 1 }, s1 = { m: 1, k: 2 }, s2 = { q: 1 }, s3 = { q: 2 };
        setPic(s0, 5); setPic(s1, 6); setPic(s2, 7); setPic(s3, 8);
        setPic(s0, 15); setPic(s1, 16);

        [
            getOwn(mono), getBig(big), getProto(child), forInSum, lenSum, dictSum,
            picSum, t3.b, s0.k, s1.k, s3.k,
        ].join();",
    );
    assert_eq!(got, "13,22,7,6,15,27,10,3,15,16,8");

    // Promote objects to old generation and force cell-table relocation during IC writes.
    // Verifies cells-pointer reload after write-barrier room requests under Miri.
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
    {
        let heap = &mut engine.realm_mut().vm.heap;
        heap.written = vec![crate::value::ObjectId::from_raw(1024).expect("id"); 32_768];
        heap.reset_room_request();
        let before = heap.cells.as_ptr();
        let after_write = eval_str(
            &mut engine,
            "setOwn(mono, 42); setPic(s0, 55); [mono.a, s0.k].join();",
        );
        assert_eq!(after_write, "42,55");
        assert_ne!(engine.realm().vm.heap.cells.as_ptr(), before);
    }
}
