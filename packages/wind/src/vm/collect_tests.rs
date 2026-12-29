// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collections that run code of the page first. An embedder writes its cached properties back
//! before every collection, and a property can have a setter.

use alloc::format;
use std::thread_local;

use crate::Engine;
use crate::builtins::promise::drain_microtasks;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

/// `deep` needs far more registers than the loops below. `setter` also makes enough garbage for
/// a collection of its own, inside the one that is about to start.
const PAGE: &str = "
    const deep = (n, fails) => {
        const a = n, b = n + 1, c = n + 2, d = n + 3, e = n + 4, f = n + 5, g = n + 6, h = n + 7;
        if (n === 0 && fails) throw new Error('from the setter');
        return n > 0 ? deep(n - 1, fails) + a + b + c + d + e + f + g + h - 8 * n - 28 : 0;
    };
    var setter = (fails) => {
        const more = [];
        for (let i = 0; i < 60; i++) more.push(new Uint8Array(50000));
        return deep(400, fails) + more.length;
    };
    0";

#[derive(Default)]
struct WritesBack {
    fails: bool,
    is_writing: bool,
    calls: u32,
    nested: u32,
}

impl HostHooks<Vm> for WritesBack {
    fn before_gc(&mut self, vm: &mut Vm) {
        if self.is_writing {
            self.nested += 1;
            return;
        }
        self.is_writing = true;
        self.calls += 1;
        let (before, len) = (vm.regs.as_ptr(), vm.regs.len());
        let name = vm.atoms.intern("setter");
        let setter = vm.global_binding(name).expect("setter").value;
        let fails = if self.fails {
            Value::TRUE
        } else {
            Value::FALSE
        };
        let result = vm.call_value(setter, Value::UNDEFINED, &[fails], self);
        assert_eq!(result.ok(), (!self.fails).then(|| Value::from_i32(60)));
        assert!(vm.regs.len() >= len && vm.regs.capacity() > 400 * 8);
        // The allocator can have found room right behind the old registers. A copy that is made
        // while they are still there has another address in any case.
        if vm.regs.as_ptr() == before {
            vm.regs = vm.regs.clone();
        }
        assert_ne!(vm.regs.as_ptr(), before);
        self.is_writing = false;
    }
}

fn run(vm: &mut Vm, host: &mut WritesBack, source: &str) -> Value {
    let result = vm.eval_source(source, host);
    result.unwrap_or_else(|error| panic!("{source}: {error}"))
}

/// Every loop adds up the same numbers. A loop that went on with the old registers would lose
/// what it adds between the collection and the next instruction that looks their address up.
#[test]
fn a_loop_goes_on_when_the_registers_move_before_a_collection() {
    for body in [
        "for (let i = 0; i < 120; i++) { sum += i; grow() }",
        "for (let i = 0; i < limit; i++) { sum += i; grow() }",
        "for (let i = limit; i-- > 0;) { grow(); sum += i }",
        "let i = 0; while (i < limit) { sum += i; i++; grow() }",
        "let i = 0; do { sum += i; grow() } while (++i < limit)",
        "let i = 0; for (;;) { if (i === limit) break; sum += i++; grow() }",
        "for (const i of list) { sum += i; grow() }",
        "for (const i in list) { sum += +i; grow() }",
        "for (const i of (function* () { for (const v of list) { grow(); yield v } })()) sum += i",
        "const reads = []; for (let i = 0; i < limit; i++) { reads.push(() => i); grow() }
         for (const read of reads) sum += read()",
        "for (let i = 0; i < limit; i++) {
             grow(); try { if (i % 3 === 0) throw i; sum += i } catch (thrown) { sum += thrown } }",
        "outer: for (let i = 0; i < limit; i += 10) for (let k = 0; ; k++) {
             if (k === 10) continue outer; sum += i + k; grow() }",
    ] {
        for fails in [false, true] {
            let mut engine = Engine::new().expect("engine");
            let vm = &mut engine.realm_mut().vm;
            let host = &mut WritesBack {
                fails,
                ..WritesBack::default()
            };
            run(vm, host, PAGE);
            let source = format!(
                "(() => {{ let sum = 0; const limit = 120, kept = [];
                     const list = Array.from({{ length: limit }}, (_, index) => index);
                     const grow = () => {{ kept.push(new Uint8Array(50000)) }};
                     {body}; return kept.length === limit ? sum : -1 }})()"
            );
            assert_eq!(run(vm, host, &source).as_i32(), Some(7140), "{body}");
            assert!(host.calls > 2 && host.nested > 0, "{body}: {}", host.calls);
        }
    }
}

/// The caller of the loop keeps its variables in the same registers, and so does a built-in
/// that calls the loop.
#[test]
fn callers_of_the_loop_find_their_registers_too() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let host = &mut WritesBack::default();
    run(vm, host, PAGE);
    let source = "(() => {
        const kept = [], loop = (from) => {
            let sum = 0;
            for (let i = from; i < from + 40; i++) { sum += i; kept.push(new Uint8Array(50000)) }
            return sum;
        };
        let own = 1; const first = loop(0); own += first;
        const others = [40, 80].map((from) => { const before = own; return loop(from) + before - own });
        return own + others[0] + others[1];
    })()";
    assert_eq!(run(vm, host, source).as_i32(), Some(7141));
    assert!(host.calls > 2, "{}", host.calls);
}

/// Jobs look for a due collection too. The job that is about to run belongs to nobody else at
/// that moment.
#[test]
fn a_job_runs_when_the_registers_move_before_it() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let host = &mut WritesBack::default();
    run(vm, host, PAGE);
    let source = "var sum = 0; const kept = [], step = ({ left }) => {
            kept.push(new Uint8Array(50000)); sum += left;
            if (left > 0) Promise.resolve({ left: left - 1 }).then(step) };
        step({ left: 120 }); 0";
    run(vm, host, source);
    drain_microtasks(vm, host, usize::MAX).expect("jobs");
    assert_eq!(run(vm, host, "sum").as_i32(), Some(7260));
    assert!(host.calls > 2, "{}", host.calls);
}

#[test]
fn convert_to_dict_does_not_retain_overwritten_inline_properties() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"var holder = JSON.parse('{"a":1,"b":2,"keep":3}');
             holder.a = { tag: 1 };
             holder.b = { tag: 2 };
             holder.keep = { tag: 3 };
             var refA = new WeakRef(holder.a);
             var refB = new WeakRef(holder.b);
             var refKeep = new WeakRef(holder.keep);
             Object.defineProperty(holder, '5', { value: 1 });
             delete holder.b;
             holder.a = null;"#,
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    let holder_atom = vm.intern("holder");
    let holder_id = vm
        .global_binding(holder_atom)
        .expect("holder")
        .value
        .as_object()
        .expect("holder obj");
    assert!(vm.heap.inline_cap(holder_id) >= 3);
    assert_eq!(vm.heap.shape_of(holder_id), crate::value::ShapeId::DICT);
    vm.collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script(
                "String(refA.deref()) + '|' + String(refB.deref()) + '|' + refKeep.deref().tag"
            )
            .expect("after gc"),
        "undefined|undefined|3"
    );
}

#[test]
fn method_call_does_not_retain_previous_rewound_result_across_gc() {
    use core::cell::Cell;
    use crate::value::ObjectId;

    thread_local! {
        static PREV: Cell<Option<ObjectId>> = const { Cell::new(None) };
    }

    fn track(
        _vm: &mut Vm,
        _host: &mut dyn HostHooks<Vm>,
        _this: Value,
        args: &[Value],
    ) -> Result<Value, crate::error::JsError> {
        PREV.with(|cell| cell.set(args.first().and_then(|v| v.as_object())));
        Ok(Value::UNDEFINED)
    }

    fn collect_and_check(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, crate::error::JsError> {
        vm.collect_garbage(host);
        let dead = PREV.with(|cell| cell.get().is_some_and(|id| !vm.heap.is_live(id)));
        Ok(if dead { Value::TRUE } else { Value::FALSE })
    }

    PREV.with(|cell| cell.set(None));
    let mut engine = Engine::new().expect("engine");
    {
        let vm = &mut engine.realm_mut().vm;
        let t_atom = vm.atoms.intern("trackObj");
        let t_fn = vm.register_native(t_atom, track);
        vm.declare_global(t_atom, t_fn, true);
        let c_atom = vm.atoms.intern("collectAndCheck");
        let c_fn = vm.register_native(c_atom, collect_and_check);
        vm.declare_global(c_atom, c_fn, true);
    }
    let source = r#"(() => {
        "use strict";
        const ex = {};
        let hasPrev = false;
        let collected = 0;
        let fail = false;
        function work(i) {
            if (fail) throw new Error("boom");
            if (hasPrev && collectAndCheck()) collected++;
            const ast = { tag: i };
            trackObj(ast);
            hasPrev = true;
            return ast;
        }
        Object.defineProperty(ex, "work", { enumerable: true, get: () => work });
        const counts = [0, 1, 2, 3, 4, 5].map((i) => {
            const ast = ex.work(i);
            return ast.tag;
        });
        let kept = { tag: 99 };
        for (let i = 0; i < 4; i++) kept = ex.work(i);
        fail = true;
        let caught = "";
        try { kept = ex.work(77); } catch (e) { caught = e.message + ":" + kept.tag; }
        return [counts.join(","), collected, caught].join("|");
    })()"#;
    let got = engine.eval_script(source).expect("run");
    PREV.with(|cell| cell.set(None));
    assert_eq!(got, "0,1,2,3,4,5|6|boom:3");
}

/// Boxed primitives and collection iterators have the shape of a dictionary, but keep what they
/// hold in an inline slot.
#[test]
fn values_in_inline_slots_of_dictionary_objects_survive() {
    let cases = [
        (
            "(() => new Map([['key' + 1, 'val' + 2]]).entries())()",
            "x.next().value.join()",
            "key1,val2",
        ),
        (
            "(() => new Set(['key' + 1]).values())()",
            "x.next().value",
            "key1",
        ),
        ("Object('boxed' + 1)", "x.valueOf()", "boxed1"),
        (
            "Object(98765432109876543210n * 3n)",
            "String(x.valueOf())",
            "296296296329629629630",
        ),
        (
            "Object(Symbol('desc' + 1))",
            "x.valueOf().description",
            "desc1",
        ),
    ];
    let reuse_freed_memory = "for (let i = 0, kept = []; i < 3000; i++) {
        kept.push(new Map([['k' + i, 'v' + i]]), Object('s' + i), 10n ** 20n + BigInt(i), Symbol('d' + i));
    }";
    for (create, read, expected) in cases {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(&format!("var x = {create}; 0"))
            .expect("setup");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        engine.eval_script(reuse_freed_memory).expect("allocations");
        assert_eq!(engine.eval_script(read).expect(read), expected, "{create}");
    }
}
