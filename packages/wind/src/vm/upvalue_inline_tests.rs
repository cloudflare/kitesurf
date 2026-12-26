// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::{DefaultHost, Engine};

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
fn constructing_a_bound_function_with_arguments_reads_the_prototype_once() {
    let source = "(() => {
        const seen = [];
        function F(a, b) { this.s = a + b; this.nt = new.target === NT; }
        const B = F.bind(null, 1, 2);
        function N() {}
        const NT = new Proxy(N, { get(t, k) { seen.push(String(k)); return t[k]; } });
        const o = Reflect.construct(B, [], NT);
        const p = new B();
        const own = Object.getPrototypeOf(o) === N.prototype;
        return [o.s, o.nt, own, seen.join(), p.s, p instanceof F].join('|');
    })()";
    let mut engine = Engine::new().expect("engine");
    let out = engine.eval_script(source).expect("script");
    assert_eq!(out, "3|true|true|prototype|3|true");
}
