// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use alloc::vec;

#[cfg(all(not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
use crate::counters::{Event, total};
use crate::error::JsError;
use crate::host::{HostHandle, HostHooks};
use crate::value::Value;
use crate::{DefaultHost, Vm};

#[cfg(all(not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
use super::stress::with_armed_table;
use super::stress::{
    MemStore, eval_i32, eval_str_vm, install_stress_natives, mini_vm, move_cells, move_regs,
    reset_stress, stress_counts,
};

#[test]
fn mini_reentry() {
    let mut vm = mini_vm();
    install_stress_natives(&mut vm);
    reset_stress(3, 4, &[], None);

    let gc_before = vm.heap.gc_count();
    let cap_before = vm.regs.capacity();
    let deep = eval_i32(
        &mut vm,
        "function deep110(n) {
            const k0 = 1, k1 = 2, k2 = 3, k3 = 4, k4 = 5, k5 = 6, k6 = 7, k7 = 8;
            if (n <= 0) return k0 + k1 + k2 + k3 + k4 + k5 + k6 + k7;
            return deep110(n - 1) + 1;
        }
        deep110(110)",
    );
    assert_eq!(deep, 146);
    assert!(vm.regs.capacity() > cap_before);

    assert_eq!(
        eval_i32(
            &mut vm,
            "function addSite(o) {
                let a = 1, b = 2, c = 3, d = 4;
                const s = o + 10;
                let t = a; a = b; b = c; c = d; d = t;
                const r = { k: s };
                return r.k * 1000 + a * 100 + b * 10 + c + d;
            }
            addSite({ valueOf() { return tick(2); } })",
        ),
        12235
    );
    assert_eq!(
        eval_i32(
            &mut vm,
            "function loopSite(lim) {
                let s = 0;
                for (let i = 0; i < lim; i++) s += i * 2 + 1;
                switch (lim - 0) {
                    case 1: return s + 100;
                    case 3: return s + 300;
                    default: return -1;
                }
            }
            loopSite({ valueOf() { return tick(3); } })",
        ),
        309
    );
    assert_eq!(
        eval_i32(
            &mut vm,
            "var acc = {
                raw: 5,
                get v() { return tick(this.raw) + 1; },
                set v(n) { this.raw = tick(n) * 2; }
            };
            function accSite(o) {
                const k = 7;
                o.v = o.v + k;
                return o.raw + k + o.v;
            }
            accSite(acc)",
        ),
        60
    );
    assert_eq!(
        eval_i32(
            &mut vm,
            "function keySite(a) {
                const i = { toString() { return tick('1'); } };
                a[i] = a[i] + 5;
                return a[1] + a[2];
            }
            keySite([10, 20, 30])",
        ),
        55
    );
    assert_eq!(
        eval_i32(
            &mut vm,
            "function throwSite(o) {
                const tag = 't';
                let n = 1;
                try { n = o.bad; } catch (e) { n = e + 10; } finally { n += tag.length; }
                return n + o.ok;
            }
            throwSite({ ok: 3, get bad() { tick(0); throw 30; } })",
        ),
        44
    );
    let panic_script = "function panicSite() {
        const a = 4, b = 6;
        const hit = survive(function () {
            const pad = [1, 2, 3];
            return pad.length + boom();
        });
        return hit * 100 + a * b;
    }
    panicSite()";
    let err = vm
        .eval_source(panic_script, &mut DefaultHost)
        .expect_err("poisoned eval");
    assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
    assert!(vm.is_poisoned());
    assert!(vm.heap.gc_count() > gc_before);

    // The rest of the scenario needs a VM that was not poisoned by the caught panic.
    let mut vm = mini_vm();
    install_stress_natives(&mut vm);
    reset_stress(3, 4, &[], None);
    let gc_before = vm.heap.gc_count();
    assert_eq!(
        eval_i32(
            &mut vm,
            "function rec(n) {
                const k = 3;
                if (n === 0) return tick(0) + k;
                return call(rec, n - 1) + k * n;
            }
            rec(3)",
        ),
        21
    );
    let for_in = eval_i32(
        &mut vm,
        "function forInMut() {
            let o = { a: 1, b: 2, c: 3, d: 4 };
            let s = 0;
            for (let k in o) {
                tick(0);
                if (k === 'b') { delete o.c; o.e = 0; }
                if (o[k] !== undefined) s = s + o[k];
            }
            return s;
        }
        forInMut()",
    );
    assert_eq!(for_in, 7);
    let rest = eval_i32(
        &mut vm,
        "function sumRest(a, b, ...rest) {
            let s = arguments.length;
            for (let i = 0; i < rest.length; i++) s = s + rest[i];
            return s + a + b;
        }
        sumRest(10, 20, 30)",
    );
    assert_eq!(rest, 63);
    assert_eq!(for_in + rest, 70);

    let (ticks, cell_moves, reg_moves, _, _) = stress_counts();
    assert!(ticks > 0);
    assert!(cell_moves > 0);
    assert!(reg_moves > 0);
    assert!(vm.heap.gc_count() > gc_before);
}

#[test]
fn mini_code_writes() {
    let mut vm = mini_vm();
    install_stress_natives(&mut vm);
    reset_stress(4, 0, &[], None);

    eval_i32(
        &mut vm,
        "delete (globalThis.tmp = 1, globalThis).tmp;
        var g1 = 10, g2 = 20;
        function gq(x) {
            if (x === 0) {
                call(gq, 1);
                const o = { valueOf() { return gq(2); } };
                return (o + g1) + g2;
            }
            g2 = g2 + x;
            return g1 + g2;
        }
        0",
    );
    assert_eq!(eval_i32(&mut vm, "gq(0)"), 66);
    assert_eq!(eval_i32(&mut vm, "gq(1)"), 34);
    assert_eq!(eval_i32(&mut vm, "gq(1)"), 35);
    assert_eq!(eval_i32(&mut vm, "(0, eval)('let g1 = 1; g1')"), 1);
    assert_eq!(eval_i32(&mut vm, "gq(1)"), 36);

    assert_eq!(
        eval_i32(
            &mut vm,
            "globalThis.sg = 5;
            function readSg() { return sg; }
            readSg() + readSg()",
        ),
        10
    );
    assert_eq!(eval_i32(&mut vm, "let sg = 7; readSg()"), 7);

    assert_eq!(
        eval_i32(
            &mut vm,
            "var depth = 0;
            var shapes = [
                { k: 1 }, { a: 0, k: 2 }, { b: 0, k: 3 }, { c: 0, k: 4 },
                { d: 0, k: 5 }, { e: 0, k: 6 }, { f: 0, k: 7 }, { g: 0, k: 8 },
                { h: 0, k: 9 },
            ];
            function site(o) { return o.k; }
            var hot = {
                get k() {
                    if (depth < 9) {
                        const s = shapes[depth++];
                        tick(0);
                        return site(s) + site(hot);
                    }
                    return 0;
                }
            };
            site(hot)",
        ),
        45
    );

    assert_eq!(
        eval_i32(
            &mut vm,
            "function mkP() {
                return class {
                    #p = 1;
                    read(cb) {
                        const a = this.#p;
                        cb();
                        return a + this.#p;
                    }
                };
            }
            var PA = mkP();
            new PA().read(() => { new (mkP())().read(() => 0); new (mkP())(); })",
        ),
        2
    );

    assert_eq!(
        eval_i32(
            &mut vm,
            "class Base {
                b = tick(1);
                constructor(x) { this.x = x; }
            }
            class Sub extends Base {
                s = tick(this.x) + 1;
            }
            var sub = new Sub(4);
            sub.b * 100 + sub.s * 10 + sub.x",
        ),
        154
    );

    assert_eq!(
        eval_i32(
            &mut vm,
            "function tagSite() {
                tick(0);
                function tag(strings) { return strings.length; }
                return tag`a${1}b`;
            }
            tagSite() + tagSite()",
        ),
        4
    );

    let (ticks, cell_moves, reg_moves, _, _) = stress_counts();
    assert!(ticks > 0);
    assert!(cell_moves > 0);
    assert!(reg_moves > 0);
}

#[test]
fn mini_ic_moves() {
    let mut vm = mini_vm();
    install_stress_natives(&mut vm);
    reset_stress(0, 0, &[], None);

    #[cfg(all(not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
    {
        eval_i32(
            &mut vm,
            "function setOwn(o, v) { o.a = v; }
            function setPic(o, v) { o.a = v; }
            function setTrans(o, v) { o.b = v; }
            var w1 = { a: 1 }, w2 = { a: 1 }, w3 = { b: 1, a: 2 }, w4 = { c: 1 }, w5 = { a: 1 };
            setOwn(w1, 2); setPic(w2, 3); setPic(w3, 4); setPic(w4, 5); setTrans(w5, 6);
            setOwn(w1, 7); setPic(w2, 8); setPic(w3, 9); setPic(w4, 10); setTrans(w5, 11);
            var ownObj = { a: 1 }, picOwn = { b: 1, a: 2 }, picTrans = { c: 1 }, transObj = { a: 1 };
            function setMonoP(o, v) { o.b = v; }
            function setPicP(o, v) { o.b = v; }
            var warm = { z: 1 }, first = { z: 2 }, second = { z: 3 };
            for (let i = 0; i < 3; i++) {
                setMonoP({ __proto__: warm }, i);
                setPicP({ __proto__: warm }, i);
                setPicP({ c: 1 }, i);
            }
            0",
        );
        vm.collect_garbage(&mut DefaultHost);
        eval_i32(
            &mut vm,
            "var mono = { __proto__: first }, pic = { __proto__: second }; 0",
        );
        for (call, read, expected) in [
            ("setOwn(ownObj, 42)", "ownObj.a", 42),
            ("setPic(picOwn, 77)", "picOwn.a", 77),
            ("setPic(picTrans, 88)", "picTrans.a", 88),
            ("setTrans(transObj, 99)", "transObj.b", 99),
            ("setMonoP(mono, 42)", "mono.b", 42),
            ("setPicP(pic, 77)", "pic.b", 77),
        ] {
            with_armed_table(&mut vm, |vm| {
                let misses_before = total(Event::WriteMiss);
                let _ = vm.eval_source(call, &mut DefaultHost).expect("write");
                assert_eq!(total(Event::WriteMiss), misses_before, "{call}");
            });
            assert_eq!(eval_i32(&mut vm, read), expected, "{call}");
        }
    }

    assert_eq!(
        eval_i32(
            &mut vm,
            "var arr5 = [1, 2, 3, 4, 5];
            var dict = { tmp: 1, x: 9 };
            delete dict.tmp;
            var fi = { x: 1, y: 2, z: 3 };
            var protoP = { v: 7 };
            var protoChild = { __proto__: protoP };
            var big = {
                p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5, p6: 6, p7: 7, p8: 8,
                p9: 9, p10: 10, p11: 11, p12: 12, p13: 13, p14: 14, p15: 15, p16: 16,
                p17: 17, a: 20
            };
            function readLen(a) { return a.length; }
            function readDict(o) { return o.x; }
            function readForIn(o) {
                let s = 0;
                for (let k in o) s = s + o[k];
                return s;
            }
            function readProto(o) { return o.v; }
            function readBig(o) { return o.a; }
            readLen(arr5); readDict(dict); readForIn(fi); readProto(protoChild); readBig(big);
            readLen(arr5); readDict(dict); readForIn(fi); readProto(protoChild); readBig(big);
            tick(0);
            readLen(arr5) + readDict(dict) + readForIn(fi) + readProto(protoChild) + readBig(big)",
        ),
        47
    );

    let mut vm2 = mini_vm();
    vm2.enable_lazy_compilation_forced();
    assert_eq!(
        eval_i32(
            &mut vm2,
            "var lo = { _v: 42, get v() { return this._v; }, set v(x) { this._v = x; } }; lo.v",
        ),
        42
    );
    assert_eq!(eval_i32(&mut vm2, "lo.v = 77; lo.v"), 77);
}

struct TwoVmHost {
    other: Vm,
}

impl HostHooks<Vm> for TwoVmHost {
    fn host_call(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        let sum = eval_i32(
            &mut self.other,
            "let s = 0; for (let i = 1; i <= 10; i++) s += i; s",
        );
        move_cells(&mut self.other);
        move_regs(&mut self.other);
        self.other.collect_garbage(&mut DefaultHost);
        move_cells(vm);
        move_regs(vm);
        vm.collect_garbage(&mut DefaultHost);
        Ok(Value::from_i32(sum))
    }
}

#[test]
fn mini_suspend_evict() {
    let mut vm = mini_vm();
    install_stress_natives(&mut vm);
    let store = Arc::new(MemStore::default());
    vm.set_code_store(store.clone());
    reset_stress(0, 0, &[], Some(store));

    assert_eq!(
        eval_i32(
            &mut vm,
            "function outerS(s) {
                let cap = 10;
                const rd = () => cap;
                const kept = { tag: 32 };
                const inner = s();
                cap += 1;
                return kept.tag + rd() + inner;
            }
            outerS(suspend)",
        ),
        83
    );
    assert_eq!(eval_i32(&mut vm, "outerS(suspendBoom)"), 42);

    assert_eq!(
        eval_i32(
            &mut vm,
            "function he(x) { return x * 3 + 1; }
            function readE(o) { return o.v; }
            var ea = { k: 1, get v() { if (evict(readE)) throw 1; evictAll(); return he(this.k); } };
            var eb = { m: 2, k: 4, get v() { if (evict(readE)) throw 2; evictAll(); return he(this.k) + this.m; } };
            readE(ea) + readE(eb)",
        ),
        19
    );
    let (_, _, _, evict_refused_live, evict_succeeded) = stress_counts();
    assert!(evict_refused_live > 0);
    assert!(evict_succeeded > 0);
    assert!(vm.chunks.evictions() > 0);

    let host_sum = vm.alloc_host_object(HostHandle::new(1), true);
    let atom = vm.intern("hostSum");
    vm.declare_global(atom, host_sum, true);
    let mut two_host = TwoVmHost { other: mini_vm() };
    let text = eval_str_vm(
        &mut vm,
        &mut two_host,
        "function outerX() { let x = 7; const tag = 'outer'; const r = hostSum(); return tag + ':' + r + ':' + (x + 3); } outerX()",
    );
    assert_eq!(text, "outer:55:10");

    let cold_panic = catch_unwind(AssertUnwindSafe(|| {
        let mut cold = crate::Cold::new(vec![1u64, 2, 3, 4]);
        cold.push(5);
        panic!("cold drop boom");
    }));
    assert!(cold_panic.is_err());
}
