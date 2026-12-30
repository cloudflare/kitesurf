// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::{DefaultHost, Engine};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[test]
fn inline_upvals_closure_skips_arena_slot_survives_gc_and_frees_on_sweep() {
    let mut engine = Engine::new().expect("engine");
    let (closures_before, upvals_before) = {
        let heap = &engine.realm().vm.heap;
        (heap.closures.held_bytes(), heap.upval_lists.held_bytes())
    };
    engine
        .eval_script(
            "function make(a, b, c) {
               let d = a + 1, e = b + 2, f = c + 3, g = 4;
               globalThis.one = () => a;
               globalThis.many = () => a + b + c + d;
               globalThis.large = () => a + b + c + d + e + f + g;
               globalThis.nested = (() => () => b + c)();
               globalThis.withProp = () => a + b;
               globalThis.withProp.tag = 99;
               for (let i = 0; i < 64; i++) {
                 let k = i;
                 (() => k + a)();
               }
             }
             make(10, 20, 30);",
        )
        .expect("setup");
    assert_eq!(
        engine.realm().vm.heap.closures.held_bytes(),
        closures_before
    );
    for name in ["one", "many", "large", "nested", "withProp"] {
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.intern(name);
        let id = vm
            .global_binding(atom)
            .expect(name)
            .value
            .as_object()
            .expect("closure");
        let header = vm.heap.header(id);
        assert_ne!(header.flags & crate::heap::FLAG_INLINE_UPVALS, 0, "{name}");
        assert_ne!(header.payload as u32, 0, "{name}");
    }
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut DefaultHost);
        vm.collect_garbage(&mut DefaultHost);
        vm.heap.complete_sweep();
        assert!(vm.heap.miscounted().is_empty());
    }
    assert_eq!(
        engine
            .eval_script("[one(), many(), large(), nested(), withProp(), withProp.tag].join(',')")
            .expect("after gc"),
        "10,71,130,50,30,99"
    );
    engine
        .eval_script("one = many = large = nested = withProp = null; 0")
        .expect("drop");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.complete_sweep();
    assert!(vm.heap.miscounted().is_empty());
    assert_eq!(vm.heap.upval_lists.held_bytes(), upvals_before);
}

#[test]
fn inline_upvals_closure_spills_for_home_with_env_and_works_in_call_apply_bind_and_getters() {
    let mut engine = Engine::new().expect("engine");
    let out = engine
        .eval_script(
            "(() => {
               const base = { tag(n) { return 'b' + n; } };
               let x = 7, y = 11;
               const sub = {
                 __proto__: base,
                 m() { return super.tag(x + y); },
                 arrowMaker() { return () => super.tag(x); },
               };
               let wf;
               with ({ z: 5 }) {
                 wf = function () { return x + y + z; };
               }
               const add = (a, b) => a + b + x;
               const bound = add.bind(null, 3);
               const obj = {};
               Object.defineProperty(obj, 'v', { get: () => x });
               let gsum = 0;
               for (let i = 0; i < 10; i++) gsum += obj.v;
               x = 10;
               return [
                 sub.m(),
                 sub.arrowMaker()(),
                 wf(),
                 add.call(null, 1, 2),
                 add.apply(null, [4, 5]),
                 bound(6),
                 gsum,
                 obj.v,
               ].join(',');
             })()",
        )
        .expect("script");
    assert_eq!(out, "b21,b10,26,13,19,19,70,10");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.complete_sweep();
    assert!(vm.heap.miscounted().is_empty());
}

#[test]
fn inline_upvals_async_and_promise_chain_survive_gc() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "async function run(seed) {
               let acc = seed;
               const inc = (v) => { acc += v; return Promise.resolve(acc); };
               function* gen() { yield acc; yield acc + 1; }
               const r = await Promise.resolve(1).then(inc).then(inc);
               const g = gen();
               return [r, g.next().value, g.next().value].join(',');
             }
             var out = '';
             run(5).then(v => { out = v; });",
        )
        .expect("setup");
    crate::builtins::promise::drain_microtasks(&mut engine.realm_mut().vm, &mut DefaultHost, 4096)
        .expect("drain");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.complete_sweep();
    assert!(vm.heap.miscounted().is_empty());
    assert_eq!(engine.eval_script("out").expect("out"), "12,12,13");
}

#[test]
fn constructing_a_bound_function_with_arguments_uses_the_new_target() {
    let source = "(() => {
        function F(a, b) { this.s = a + b; this.nt = new.target === N; }
        const B = F.bind(null, 1, 2);
        function N() {}
        const o = Reflect.construct(B, [], N);
        const p = new B();
        const own = Object.getPrototypeOf(o) === N.prototype;
        return [o.s, o.nt, own, p.s, p.nt, p instanceof F].join('|');
    })()";
    let mut engine = Engine::new().expect("engine");
    let out = engine.eval_script(source).expect("script");
    assert_eq!(out, "3|true|true|3|false|true");
}

#[test]
fn fused_capture_sizes_zero_through_seven_free_list_reuse_and_special_closures() {
    let mut engine = Engine::new().expect("engine");
    let (closures_before, upvals_before) = {
        let heap = &engine.realm().vm.heap;
        (heap.closures.held_bytes(), heap.upval_lists.held_bytes())
    };
    engine
        .eval_script(
            "function outer(a, b, c) {
               let d = 4, e = 5, f = 6, g = 7;
               function mid(x, y) {
                 globalThis.f0 = () => 99;
                 globalThis.f1l = () => x;
                 globalThis.f1p = () => a;
                 globalThis.f2 = () => a + x;
                 globalThis.f3 = () => a + b + x;
                 globalThis.f4 = () => a + b + x + y;
                 globalThis.f5 = () => a + b + c + x + y;
                 globalThis.f6 = () => a + b + c + d + x + y;
                 globalThis.f7 = () => a + b + c + d + e + f + g;
               }
               return mid(10, 20);
             }
             function warm(a, b, c, d, e, f) {
               for (let i = 0; i < 80; i++) {
                 let x = i, y = i + 1;
                 (() => x)();
                 (() => a + x)();
                 (() => a + b + x)();
                 (() => a + b + x + y)();
                 (() => a + b + c + x + y)();
                 (() => a + b + c + d + x + y)();
               }
             }
             warm(1, 2, 3, 4, 5, 6);",
        )
        .expect("setup");
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut DefaultHost);
        vm.collect_garbage(&mut DefaultHost);
        vm.heap.complete_sweep();
    }
    engine.eval_script("outer(1, 2, 3)").expect("outer");
    let vm = &mut engine.realm_mut().vm;
    let f0_atom = vm.intern("f0");
    let f0 = vm
        .global_binding(f0_atom)
        .expect("f0")
        .value
        .as_object()
        .expect("closure");
    let f0_header = vm.heap.header(f0);
    assert_eq!(f0_header.flags & crate::heap::FLAG_INLINE_UPVALS, 0);
    assert_eq!(f0_header.payload as u32, 0);
    for name in ["f1l", "f1p", "f2", "f3", "f4", "f5", "f6", "f7"] {
        let atom = vm.intern(name);
        let id = vm
            .global_binding(atom)
            .expect(name)
            .value
            .as_object()
            .expect("closure");
        let header = vm.heap.header(id);
        assert_ne!(header.flags & crate::heap::FLAG_INLINE_UPVALS, 0, "{name}");
        assert_ne!(header.payload as u32, 0, "{name}");
    }
    assert_eq!(vm.heap.closures.held_bytes(), closures_before);
    vm.collect_garbage(&mut DefaultHost);
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.complete_sweep();
    assert!(vm.heap.miscounted().is_empty());
    assert_eq!(
        engine
            .eval_script("[f0(), f1l(), f1p(), f2(), f3(), f4(), f5(), f6(), f7()].join(',')")
            .expect("after gc"),
        "99,10,1,11,13,33,36,40,28"
    );
    engine
        .eval_script(
            "(() => {
               const base = { tag(n) { return 'B' + n; } };
               const obj = {
                 __proto__: base,
                 makeSpecial(a, b, c) {
                   let d = 4, e = 5, f = 6;
                   const asyncArrow = async () => super.tag(a + b);
                   function* genMany() { yield a + b + c; }
                   function* genLarge() { yield a + b + c + d + e + f; }
                   return {
                     isAsync: asyncArrow.constructor.name,
                     g1: genMany().next().value,
                     g2: genLarge().next().value,
                     p: asyncArrow(),
                   };
                 },
               };
               const r = obj.makeSpecial(1, 2, 3);
               r.p.then(v => {
                 globalThis.specialOut = [r.isAsync, r.g1, r.g2, v].join(',');
               });
             })();",
        )
        .expect("special setup");
    crate::builtins::promise::drain_microtasks(&mut engine.realm_mut().vm, &mut DefaultHost, 4096)
        .expect("drain");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.complete_sweep();
    assert!(vm.heap.miscounted().is_empty());
    assert_eq!(
        engine.eval_script("specialOut").expect("specialOut"),
        "AsyncFunction,6,21,B3"
    );
    engine
        .eval_script("f0 = f1l = f1p = f2 = f3 = f4 = f5 = f6 = f7 = specialOut = null; 0")
        .expect("drop");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.complete_sweep();
    assert!(vm.heap.miscounted().is_empty());
    assert_eq!(vm.heap.upval_lists.held_bytes(), upvals_before);
}

#[test]
fn wide_closures_slab_and_overflow_survive_gc_and_free_on_sweep() {
    let mut decls = String::new();
    for i in 0..520 {
        if i > 0 {
            decls.push_str(", ");
        }
        decls.push_str(&format!("v{i} = {}", i + 1));
    }
    let sum = |n: usize| -> String {
        (0..n)
            .map(|i| format!("v{i}"))
            .collect::<Vec<_>>()
            .join(" + ")
    };
    let s10 = sum(10);
    let s11 = sum(11);
    let s40 = sum(40);
    let s520 = sum(520);
    let script = format!(
        "function outer() {{
           let {decls};
           globalThis.w10 = () => {s10};
           globalThis.w40 = () => {{ v0 += 100; return {s40}; }};
           globalThis.w520 = () => {s520};
           function mid() {{
             let m0 = 7, m1 = 8;
             globalThis.nested12 = () => m0 + m1 + {s10};
           }}
           mid();
           for (let i = 0; i < 80; i++) {{
             (() => i + {s11})();
           }}
         }}
         outer();"
    );
    let mut engine = Engine::new().expect("engine");
    let upvals_before = engine.realm().vm.heap.upval_lists.held_bytes();
    engine.eval_script(&script).expect("setup");
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut DefaultHost);
        vm.collect_garbage(&mut DefaultHost);
        vm.heap.complete_sweep();
        assert!(vm.heap.miscounted().is_empty());
    }
    assert_eq!(
        engine
            .eval_script("[w10(), w40(), w10(), nested12(), w520()].join(',')")
            .expect("after gc"),
        "55,920,155,170,135560"
    );
    engine
        .eval_script("w10 = w40 = nested12 = w520 = null; 0")
        .expect("drop");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.complete_sweep();
    assert!(vm.heap.miscounted().is_empty());
    assert_eq!(vm.heap.upval_lists.held_bytes(), upvals_before);
}
