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

#[cfg(not(target_arch = "wasm32"))]
#[allow(
    unsafe_code,
    reason = "native allocator Miri test drives unsafe GlobalAlloc API"
)]
mod native_alloc_miri {
    use crate::native_alloc::SmallAlloc;
    use alloc::vec::Vec;
    use core::alloc::{GlobalAlloc, Layout};
    use std::sync::{Arc, Barrier};
    use std::thread;

    #[derive(Clone, Copy)]
    pub(super) struct SendPtr(pub *mut u8);

    // SAFETY: every scenario joins the receiving thread before the allocation is
    // freed, so moving the pointer across threads keeps it live and uniquely owned.
    unsafe impl Send for SendPtr {}

    pub(super) fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }

    pub(super) fn alloc(layout: Layout) -> *mut u8 {
        // SAFETY: `layout` is valid and the returned allocation is freed with the
        // same layout; scenarios keep every pointer live until its deallocation.
        unsafe { SmallAlloc.alloc(layout) }
    }

    pub(super) fn alloc_zeroed(layout: Layout) -> *mut u8 {
        // SAFETY: `layout` is valid and the returned allocation is freed with the
        // same layout; scenarios keep every pointer live until its deallocation.
        unsafe { SmallAlloc.alloc_zeroed(layout) }
    }

    pub(super) fn dealloc(ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `SmallAlloc` with this exact `layout` and is no
        // longer accessed after this call; scenarios uphold the deallocation contract.
        unsafe { SmallAlloc.dealloc(ptr, layout) }
    }

    pub(super) fn realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `ptr` is live with `layout`, `new_size` is valid for its alignment,
        // and the returned pointer is checked and freed with the new layout.
        unsafe { SmallAlloc.realloc(ptr, layout, new_size) }
    }

    pub(super) fn fill(ptr: *mut u8, len: usize, value: u8) {
        // SAFETY: `ptr` points to `len` live bytes of a test allocation.
        // The write stays inside that allocation for the test's lifetime.
        unsafe { ptr.write_bytes(value, len) }
    }

    pub(super) fn all_equal(ptr: *mut u8, len: usize, value: u8) -> bool {
        // SAFETY: `ptr` points to `len` live bytes of a test allocation.
        // The shared slice only reads those initialized bytes during the call.
        unsafe {
            core::slice::from_raw_parts(ptr, len)
                .iter()
                .all(|&byte| byte == value)
        }
    }

    pub(super) fn single_thread_lifecycle() {
        for &size in &[1usize, 8, 24, 48, 64, 80, 96] {
            for &align in &[1usize, 4, 8] {
                let l = layout(size, align);
                let count = match size {
                    1 | 8 => 12,
                    24 => 22,
                    48 => 14,
                    64 => 10,
                    _ => 8,
                };
                let mut ptrs = Vec::with_capacity(count);
                for i in 0..count {
                    let ptr = alloc(l);
                    assert!(!ptr.is_null());
                    assert_eq!(ptr.addr() % align, 0);
                    let tag = ((i * 13 + size) & 0xff) as u8;
                    fill(ptr, size, tag);
                    ptrs.push((ptr, tag));
                }
                for &(ptr, tag) in &ptrs {
                    assert!(all_equal(ptr, size, tag));
                }
                for (ptr, _) in ptrs {
                    dealloc(ptr, l);
                }
            }
        }
        let l96 = layout(96, 8);
        let mut slots = Vec::new();
        for i in 0..56 {
            let ptr = alloc(l96);
            assert!(!ptr.is_null());
            let tag = (i as u8) | 1;
            fill(ptr, 96, tag);
            slots.push((ptr, tag));
        }
        for &(ptr, tag) in &slots {
            assert!(all_equal(ptr, 96, tag));
        }
        for (ptr, _) in slots {
            dealloc(ptr, l96);
        }
        let l64 = layout(64, 8);
        let l80 = layout(80, 8);
        let mut slots = Vec::new();
        for i in 0..56 {
            let ptr = alloc(l96);
            assert!(!ptr.is_null());
            let tag = (i as u8) | 1;
            fill(ptr, 96, tag);
            slots.push((ptr, tag));
        }
        let p64 = alloc(l64);
        let p80 = alloc(l80);
        assert!(!p64.is_null());
        assert!(!p80.is_null());
        fill(p64, 64, 0x64);
        fill(p80, 80, 0x80);
        dealloc(p64, l64);
        dealloc(p80, l80);
        for &(ptr, tag) in &slots {
            assert!(all_equal(ptr, 96, tag));
        }
        for (ptr, _) in slots {
            dealloc(ptr, l96);
        }
        let small = layout(64, 8);
        let dirty = alloc(small);
        fill(dirty, 64, 0xff);
        dealloc(dirty, small);
        let zero = alloc_zeroed(small);
        assert!(!zero.is_null());
        assert!(all_equal(zero, 64, 0));
        dealloc(zero, small);
        let large = layout(512, 8);
        let big = alloc_zeroed(large);
        assert!(!big.is_null());
        assert!(all_equal(big, 512, 0));
        dealloc(big, large);
        let over = layout(64, 16);
        let aligned = alloc_zeroed(over);
        assert!(!aligned.is_null());
        assert_eq!(aligned.addr() % 16, 0);
        assert!(all_equal(aligned, 64, 0));
        dealloc(aligned, over);

        let l17 = layout(17, 8);
        let first = alloc(l17);
        fill(first, 17, 0x11);
        let same = realloc(first, l17, 24);
        assert_eq!(same, first);
        let l24 = layout(24, 8);
        fill(same, 24, 0x11);
        let grown = realloc(same, l24, 64);
        assert!(!grown.is_null());
        assert!(all_equal(grown, 24, 0x11));
        let l64 = layout(64, 8);
        fill(grown, 64, 0x11);
        let shrunk = realloc(grown, l64, 32);
        assert!(!shrunk.is_null());
        assert!(all_equal(shrunk, 32, 0x11));
        let l32 = layout(32, 8);
        fill(shrunk, 32, 0x22);
        let large = realloc(shrunk, l32, 512);
        assert!(!large.is_null());
        assert!(all_equal(large, 32, 0x22));
        let l512 = layout(512, 8);
        fill(large, 512, 0x33);
        let small_again = realloc(large, l512, 32);
        assert!(!small_again.is_null());
        assert!(all_equal(small_again, 32, 0x33));
        let l32b = layout(32, 8);
        fill(small_again, 32, 0x44);
        let large_again = realloc(small_again, l32b, 512);
        assert!(!large_again.is_null());
        assert!(all_equal(large_again, 32, 0x44));
        let l512b = layout(512, 8);
        fill(large_again, 512, 0x55);
        let huge = realloc(large_again, l512b, 1024);
        assert!(!huge.is_null());
        assert!(all_equal(huge, 512, 0x55));
        dealloc(huge, layout(1024, 8));
    }

    pub(super) fn concurrent_stress() {
        let l = layout(96, 8);
        let mut slots = Vec::new();
        for _ in 0..56 {
            let ptr = alloc(l);
            assert!(!ptr.is_null());
            fill(ptr, 96, 0x6b);
            slots.push(SendPtr(ptr));
        }
        let worker_b: Vec<SendPtr> = slots[8..32].to_vec();
        let worker_c: Vec<SendPtr> = slots[32..56].to_vec();
        let barrier = Arc::new(Barrier::new(2));
        let barrier_b = barrier.clone();
        let b = thread::spawn(move || {
            barrier_b.wait();
            for ptr in worker_b {
                dealloc(ptr.0, l);
            }
        });
        let barrier_c = barrier.clone();
        let c = thread::spawn(move || {
            barrier_c.wait();
            for ptr in worker_c {
                dealloc(ptr.0, l);
            }
        });
        let mut local = Vec::new();
        for i in 0..64 {
            let ptr = alloc(l);
            assert!(!ptr.is_null());
            fill(ptr, 96, 0x7c);
            if i % 2 == 0 {
                local.push(ptr);
            } else {
                dealloc(ptr, l);
            }
        }
        b.join().unwrap();
        c.join().unwrap();
        for &ptr in &slots[0..8] {
            assert!(all_equal(ptr.0, 96, 0x6b));
            dealloc(ptr.0, l);
        }
        for ptr in local {
            assert!(all_equal(ptr, 96, 0x7c));
            dealloc(ptr, l);
        }
    }

    pub(super) fn abandon_and_fresh_thread() {
        let live = thread::spawn(|| {
            let l = layout(96, 8);
            let mut slots = Vec::new();
            for i in 0..60 {
                let ptr = alloc(l);
                assert!(!ptr.is_null());
                let tag = (i as u8) | 1;
                fill(ptr, 96, tag);
                slots.push((SendPtr(ptr), tag));
            }
            for &(ptr, _) in &slots[0..10] {
                dealloc(ptr.0, l);
            }
            slots[10..].to_vec()
        })
        .join()
        .unwrap();
        let handle = thread::spawn(move || {
            let l = layout(96, 8);
            for (ptr, tag) in live {
                assert!(all_equal(ptr.0, 96, tag));
                dealloc(ptr.0, l);
            }
        });
        handle.join().unwrap();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn miri_native_alloc() {
    std::thread::spawn(native_alloc_miri::single_thread_lifecycle)
        .join()
        .unwrap();
    std::thread::spawn(native_alloc_miri::concurrent_stress)
        .join()
        .unwrap();
    std::thread::spawn(native_alloc_miri::abandon_and_fresh_thread)
        .join()
        .unwrap();
    std::thread::spawn(|| {
        crate::native_alloc::test_exercise_global_heap();
        crate::native_alloc::test_exercise_post_dtor();
    })
    .join()
    .unwrap();
}
