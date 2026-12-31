// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests and negative controls for execution budget, termination,
//! unwind poisoning, and core dispatch safety.

use alloc::format;
use alloc::vec::Vec;
use std::thread_local;

use crate::error::{ErrorKind, JsError, TerminationReason};
use crate::vm::FUEL_EXHAUSTED_MESSAGE;
use crate::{DefaultHost, Engine, Realm};

#[test]
fn fuel_exhaustion_is_uncatchable_by_try_catch_and_finally() {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script("globalThis.ran = '';").expect("setup");
    engine.realm_mut().vm.reset_fuel(20);
    let err = engine
        .eval_script(
            "try {
                try { while (true) {} } catch (e) { globalThis.ran += 'catch;'; }
            } finally {
                globalThis.ran += 'finally;';
            }",
        )
        .expect_err("fuel exhaustion must escape try/catch/finally");
    assert_eq!(err.kind, ErrorKind::InternalError);
    assert_eq!(err.message, FUEL_EXHAUSTED_MESSAGE);
    assert!(engine.realm().vm.is_terminated());
    assert_eq!(
        engine.realm().vm.termination_reason(),
        Some(TerminationReason::FuelExhausted)
    );
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert!(!engine.realm().vm.is_terminated());
    assert_eq!(engine.eval_script("globalThis.ran").expect("ran"), "");
}

#[test]
fn fuel_exhaustion_is_uncatchable_by_async_and_promise_executor() {
    for source in [
        "async function run() { while (true) {} } run();",
        "new Promise(() => { while (true) {} });",
    ] {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(20);
        let err = engine
            .eval_script(source)
            .expect_err("fuel exhaustion must not become a rejected promise");
        assert_eq!(err.kind, ErrorKind::InternalError);
        assert_eq!(err.message, FUEL_EXHAUSTED_MESSAGE);
        assert!(engine.realm().vm.is_terminated());
    }
}

#[test]
fn thrown_to_error_does_not_invoke_getters_when_terminated() {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let obj = realm
        .eval_value(
            "globalThis.getterRan = 0; ({
                get name() { globalThis.getterRan++; return 'TypeError'; },
                get message() { globalThis.getterRan++; return 'evil'; },
                get stack() { globalThis.getterRan++; return 'stack'; },
            })",
            &mut host,
        )
        .expect("object");
    let expected = realm.vm.terminate(
        TerminationReason::MemoryLimit,
        JsError::from_static(ErrorKind::InternalError, "memory limit"),
    );
    let actual = super::exception::thrown_to_error(&mut realm.vm, &mut host, obj);
    assert_eq!(actual, expected);
    realm.vm.terminated = None;
    realm.vm.termination_error = None;
    realm.vm.reset_fuel(u64::MAX);
    let count = realm
        .eval_value("globalThis.getterRan", &mut host)
        .expect("count");
    assert_eq!(count.as_i32(), Some(0));
}

#[test]
fn ordinary_exceptions_remain_catchable_negative_control() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(10_000);
    let out = engine
        .eval_script(
            "let log = '';
             try { try { throw new TypeError('ok'); } catch (e) { log += e.name; } }
             finally { log += ':fin'; }
             log",
        )
        .expect("ordinary throw caught");
    assert_eq!(out, "TypeError:fin");
    assert!(!engine.realm().vm.is_terminated());
}

#[test]
fn bounded_call_tree_within_budget_succeeds() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(500);
    assert_eq!(
        engine
            .eval_script("function f(n) { return n <= 1 ? 1 : f(n - 1) + 1; } f(10)")
            .expect("small recursion"),
        "10"
    );
}

#[test]
fn poison_guard_enforces_unwind_safety() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;

    // Negative control: disarmed PoisonGuard leaves VM healthy.
    {
        let guard = realm.vm.begin_critical_section();
        guard.disarm();
    }
    assert!(!realm.vm.is_poisoned());
    assert_eq!(
        realm
            .eval_value("20 + 22", &mut host)
            .expect("healthy vm")
            .as_i32(),
        Some(42)
    );

    // Armed PoisonGuard poisons VM on panic unwind and blocks future execution.
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        let _guard = realm.vm.begin_critical_section();
        panic!("simulated vm invariant panic");
    }));
    assert!(unwound.is_err());
    assert!(realm.vm.is_poisoned());
    assert!(realm.vm.is_terminated());
    assert_eq!(
        realm.vm.termination_reason(),
        Some(TerminationReason::Poisoned)
    );
    // reset_fuel must not resurrect a poisoned VM.
    realm.vm.reset_fuel(u64::MAX);
    assert!(realm.vm.is_poisoned());
    let err = realm
        .eval_value("1 + 1", &mut host)
        .expect_err("poisoned vm must reject evaluation");
    assert_eq!(err.kind, ErrorKind::InternalError);
    assert_eq!(err.message, super::POISONED_VM_MESSAGE);
}

#[test]
fn cross_realm_stack_guard_preserves_outer_anchor_weight() {
    let mut realm_a = Realm::new().expect("realm a");
    let mut realm_b = Realm::new().expect("realm b");
    assert_eq!(crate::nesting::limit_error_kind(), ErrorKind::SyntaxError);

    assert!(realm_a.vm.enter_stack_guard(200));
    assert_eq!(crate::nesting::limit_error_kind(), ErrorKind::RangeError);

    // Inner realm enters and leaves; must not zero realm A's anchor weight.
    assert!(realm_b.vm.enter_stack_guard(1));
    realm_b.vm.leave_stack_guard(1);
    assert_eq!(crate::nesting::limit_error_kind(), ErrorKind::RangeError);
    let (_, bytes_after_b) = crate::nesting::active_anchor(0);
    assert_eq!(bytes_after_b, 200 * 512);

    // Negative control: once outer realm leaves, anchor resets cleanly.
    realm_a.vm.leave_stack_guard(200);
    assert_eq!(crate::nesting::active_anchor(0), (0, 0));
    assert_eq!(crate::nesting::limit_error_kind(), ErrorKind::SyntaxError);
}

#[test]
fn proxy_keeps_sentinel_shape_across_get_set_has_delete() {
    let mut engine = Engine::new().expect("engine");
    let out = engine
        .eval_script(
            "let gets = 0, sets = 0, hasCount = 0, dels = 0;
             const target = { a: 1 };
             const p = new Proxy(target, {
               get(t, k, r) { gets++; return Reflect.get(t, k, r); },
               set(t, k, v, r) { sets++; return Reflect.set(t, k, v, r); },
               has(t, k) { hasCount++; return Reflect.has(t, k); },
               deleteProperty(t, k) { dels++; return Reflect.deleteProperty(t, k); }
             });
             const read = (o) => o.a;
             const write = (o, v) => { o.a = v; };
             // Warm monomorphic ICs with an empty ordinary object (ShapeId::EMPTY).
             const empty = {};
             read(empty); read(empty);
             write(empty, 9); write(empty, 10);
             // Access proxy repeatedly; every op must still trap, never hit ShapeId::EMPTY IC.
             const v1 = read(p);
             write(p, 2);
             const v2 = read(p);
             const present = ('a' in p);
             delete p.a;
             [v1, v2, present, gets, sets, hasCount, dels].join(',');",
        )
        .expect("proxy operations");
    assert_eq!(out, "1,2,true,2,1,1,1");
}

#[test]
fn shape_transition_enforces_max_total_shapes_and_new_object_validates_shapes() {
    use crate::atom::Atom;
    use crate::shape::{MAX_TOTAL_SHAPES, PropertyFlags, ShapeTable};
    use crate::value::ShapeId;

    let mut table = ShapeTable::new();
    let mut raw = 2_000_000u32;
    while table.len() < MAX_TOTAL_SHAPES {
        let shape = table.transition(ShapeId::EMPTY, Atom(raw), PropertyFlags::DEFAULT);
        assert!(shape.is_dynamic());
        raw += 1;
    }
    assert_eq!(table.len(), MAX_TOTAL_SHAPES);
    // Unconditional transition() must also fall back to DICT past MAX_TOTAL_SHAPES.
    assert_eq!(
        table.transition(ShapeId::EMPTY, Atom(raw + 1), PropertyFlags::DEFAULT),
        ShapeId::DICT
    );
    // Existing transitions still hit even at the cap (negative control).
    assert!(
        table
            .transition(ShapeId::EMPTY, Atom(2_000_000), PropertyFlags::DEFAULT)
            .is_dynamic()
    );

    // new_object falls back to EMPTY for invalid or non-EMPTY reserved sentinel shapes.
    let mut realm = Realm::new().expect("realm");
    for bad in [ShapeId::DICT.0 as u16, ShapeId::PROXY.0 as u16, 0x0FFF] {
        let obj = super::new_object(&mut realm.vm, bad);
        let id = obj.as_object().expect("object");
        assert_eq!(realm.vm.heap.header(id).shape, ShapeId::EMPTY);
    }
}

#[test]
fn cold_frame_pool_recycles_holes_and_never_reaches_u16_max_sentinel() {
    use super::frame::{CallFrameCold, ColdFrameId};

    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;

    let id0 = vm.alloc_cold_frame(CallFrameCold::new()).expect("slot 0");
    let id1 = vm.alloc_cold_frame(CallFrameCold::new()).expect("slot 1");
    let id2 = vm.alloc_cold_frame(CallFrameCold::new()).expect("slot 2");
    assert_eq!((id0.raw(), id1.raw(), id2.raw()), (0, 1, 2));

    // Freeing interior slot 1 leaves slot 2 live and recycles slot 1 on next alloc.
    vm.free_cold_frame(id1.raw());
    assert_eq!(vm.cold_frames.len(), 3);
    assert!(!vm.cold_frames[1].occupied);
    let reused = vm.alloc_cold_frame(CallFrameCold::new()).expect("reused");
    assert_eq!(reused.raw(), 1);
    assert_eq!(vm.cold_frames.len(), 3);

    // Freeing all slots empties cold_frames cleanly (negative control).
    vm.free_cold_frame(id0.raw());
    vm.free_cold_frame(reused.raw());
    vm.free_cold_frame(id2.raw());
    assert!(vm.cold_frames.is_empty());

    // Typed ColdFrameId rejects the u16::MAX sentinel unconditionally.
    assert_eq!(ColdFrameId::new(u16::MAX), None);
    assert_eq!(
        ColdFrameId::new(u16::MAX - 1).map(ColdFrameId::raw),
        Some(u16::MAX - 1)
    );
}

#[test]
fn recursive_to_primitive_and_eval_hit_stack_guard_range_error() {
    let mut engine = Engine::new().expect("engine");
    let err = engine
        .eval_script("const o = { valueOf() { return +o; } }; +o;")
        .expect_err("recursive toPrimitive must hit RangeError");
    assert_eq!(err.kind, ErrorKind::RangeError);

    let err = engine
        .eval_script("function e() { return eval('e()'); } e();")
        .expect_err("recursive direct eval must hit RangeError");
    assert_eq!(err.kind, ErrorKind::RangeError);

    // Negative control: shallow coercion and eval succeed cleanly.
    assert_eq!(
        engine
            .eval_script("const p = { valueOf() { return 21; } }; eval('(+p) * 2')")
            .expect("normal coercion and eval"),
        "42"
    );
}

#[test]
fn trivial_this_getter_preserves_undetectable_object_tag() {
    use crate::heap::SlabClass;
    use crate::value::{ShapeId, Value};

    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let obj_val = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    let id = obj_val.as_object().expect("object id");
    let undetectable = Value::undetectable_object(id);
    assert!(undetectable.is_undetectable());
    let atom = vm.intern("docAll");
    vm.declare_global(atom, undetectable, true);

    let out = engine
        .eval_script(
            "Object.defineProperty(docAll, 'self', { get() { return this; } });
             function read(x) { return x.self; }
             // Warm the accessor IC with multiple hits so TrivialGetter::This runs.
             read(docAll); read(docAll);
             const got = read(docAll);
             `${typeof got}:${got == null}:${got === docAll}`;",
        )
        .expect("trivial this getter on undetectable object");
    assert_eq!(out, "undefined:true:true");
}

#[test]
fn reset_fuel_preserves_ordinary_pending_error_and_clears_termination() {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    realm.vm.pending_error = Some(JsError::from_static(ErrorKind::TypeError, "ordinary"));
    realm.vm.reset_fuel(1_000);
    let kept = realm
        .vm
        .take_pending_error()
        .expect("ordinary pending_error preserved");
    assert_eq!(kept.kind, ErrorKind::TypeError);
    assert_eq!(kept.message, "ordinary");

    let _ = realm.vm.terminate(
        TerminationReason::FuelExhausted,
        JsError::from_static(ErrorKind::InternalError, FUEL_EXHAUSTED_MESSAGE),
    );
    assert!(realm.vm.pending_error.is_none());
    realm.vm.reset_fuel(u64::MAX);
    assert_eq!(
        realm
            .eval_value("1 + 2", &mut host)
            .expect("after reset")
            .as_i32(),
        Some(3)
    );
}

#[test]
fn engine_shape_builders_work_at_shape_limit_while_page_literals_use_dict() {
    use crate::atom::Atom;
    use crate::shape::{MAX_TOTAL_SHAPES, PropertyFlags};
    use crate::value::ShapeId;

    let mut engine = Engine::new().expect("engine");
    {
        let vm = &mut engine.realm_mut().vm;
        vm.heap.regexp_lookups.match_shape = None;
        vm.heap.regexp_lookups.object_shape = None;
        vm.intrinsics.iter_result_shape = None;
        let mut raw = 3_000_000u32;
        while vm.heap.shapes.len() < MAX_TOTAL_SHAPES {
            let s = vm
                .heap
                .shapes
                .transition(ShapeId::EMPTY, Atom(raw), PropertyFlags::DEFAULT);
            assert!(s.is_dynamic());
            raw += 1;
        }
    }
    let out = engine
        .eval_script(
            "const d = Object.getOwnPropertyDescriptor({ a: 1 }, 'a').value;
             const m = /a(b)/.exec('ab')[1];
             const it = [1][Symbol.iterator]().next().value;
             const rev = JSON.parse('{\"k\":9}', (k, v) => v).k;
             globalThis.freshLit = { fresh_alpha_1: 11, fresh_beta_2: 22 };
             `${d}:${m}:${it}:${rev}:${freshLit.fresh_alpha_1 + freshLit.fresh_beta_2}`;",
        )
        .expect("engine builders and fresh object literal at shape limit");
    assert_eq!(out, "1:b:1:9:33");

    let mut host = DefaultHost;
    let lit = engine
        .realm_mut()
        .eval_value("globalThis.freshLit", &mut host)
        .expect("freshLit");
    let lit_id = lit.as_object().expect("object");
    let header = engine.realm().vm.heap.header(lit_id);
    assert_eq!(header.shape, ShapeId::DICT);
    assert_ne!(header.aux, 0);

    let before_page = engine.realm().vm.heap.shapes.len();
    let _ = engine
        .eval_script("({ fresh_gamma_3: 3, fresh_delta_4: 4 }).fresh_delta_4")
        .expect("fresh literal stays dict");
    assert_eq!(engine.realm().vm.heap.shapes.len(), before_page);
}

#[test]
fn async_gen_for_await_fuel_exhaustion_terminates_uncatchably() {
    let source = "async function* inner() { yield 1; yield 2; yield 3; }
         async function* outer() {
             globalThis.entered = 1;
             for await (const x of inner()) { yield x; }
         }
         outer().next();";
    let mut completed = false;
    let mut stopped_inside = false;
    for fuel in 1..=1000u64 {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(fuel);
        match engine.eval_script(source) {
            Ok(_) => {
                assert!(engine.realm().vm.fuel > 0, "fuel={fuel} must leave fuel");
                completed = true;
                break;
            }
            Err(err) => {
                assert_eq!(err.kind, ErrorKind::InternalError, "fuel={fuel}");
                assert_eq!(err.message, FUEL_EXHAUSTED_MESSAGE, "fuel={fuel}");
                assert!(engine.realm().vm.is_terminated(), "fuel={fuel}");
                assert_eq!(
                    engine.realm().vm.termination_reason(),
                    Some(TerminationReason::FuelExhausted),
                    "fuel={fuel}"
                );
                engine.realm_mut().vm.reset_fuel(u64::MAX);
                if engine
                    .eval_script("globalThis.entered === 1")
                    .expect("entered flag")
                    == "true"
                {
                    stopped_inside = true;
                }
            }
        }
    }
    assert!(
        completed,
        "the script must finish with fuel left at some fuel"
    );
    assert!(
        stopped_inside,
        "at least one fuel amount must stop inside the generator"
    );
}

#[test]
fn poisoned_vm_refuses_microtask_drain() {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let _ = realm
        .eval_value(
            "globalThis.ranJob = 0; Promise.resolve().then(() => { globalThis.ranJob++; });",
            &mut host,
        )
        .expect("queue job");
    realm.vm.poison();
    let err = crate::builtins::promise::drain_microtasks(&mut realm.vm, &mut host, 10)
        .expect_err("poisoned VM must refuse microtask drain");
    assert_eq!(err.kind, ErrorKind::InternalError);
    assert!(realm.vm.is_poisoned());
}

#[test]
fn thrown_to_error_stops_after_name_getter_exhausts_fuel() {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let obj = realm
        .eval_value(
            "globalThis.msgRan = 0; ({
                get name() { while (true) {} },
                get message() { globalThis.msgRan++; return 'bad'; },
                get stack() { globalThis.msgRan++; return 'bad'; },
            })",
            &mut host,
        )
        .expect("object");
    realm.vm.reset_fuel(15);
    let err = super::exception::thrown_to_error(&mut realm.vm, &mut host, obj);
    assert_eq!(err.kind, ErrorKind::InternalError);
    assert_eq!(err.message, FUEL_EXHAUSTED_MESSAGE);
    assert!(realm.vm.is_terminated());
    realm.vm.reset_fuel(u64::MAX);
    assert_eq!(
        realm
            .eval_value("globalThis.msgRan", &mut host)
            .expect("msgRan")
            .as_i32(),
        Some(0)
    );
}

#[test]
fn coercion_depth_succeeds_without_double_charging_stack_guard() {
    use crate::host::HostHooks;
    use crate::value::Value;
    use crate::vm::{NativeFnPtr, Vm};
    use std::cell::RefCell;

    thread_local! {
        static LEVELS: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
    }
    fn probe(
        vm: &mut Vm,
        _host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        LEVELS.with(|levels| {
            levels.borrow_mut().push((vm.native_depth, vm.stack_weight));
        });
        Ok(Value::from_i32(0))
    }
    LEVELS.with(|levels| levels.borrow_mut().clear());

    let mut engine = Engine::new().expect("engine");
    {
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.intern("probe");
        let value = vm.register_native(atom, probe as NativeFnPtr);
        vm.declare_global(atom, value, true);
    }
    // Native debug frames are larger than release Wasm, so each target uses a safe depth that
    // stays below the native stack budget while verifying single-guard accounting per level.
    let depth = if cfg!(target_arch = "wasm32") {
        150
    } else {
        40
    };
    let source = format!(
        "function f(n){{return n ? +{{valueOf(){{probe(); return f(n-1)}}}} : 1}} f({depth})"
    );
    let out = engine
        .eval_script(&source)
        .expect("nested valueOf coercions must succeed");
    assert_eq!(out, "1");
    LEVELS.with(|levels| {
        let levels = levels.borrow();
        assert_eq!(levels.len(), depth);
        for (index, &(native_depth, stack_weight)) in levels.iter().enumerate() {
            let expected_depth = index as u32 + 1;
            let expected_weight = expected_depth * crate::vm::DEFAULT_CALL_STACK_WEIGHT;
            assert_eq!(
                native_depth, expected_depth,
                "level {} native_depth",
                expected_depth
            );
            assert_eq!(
                stack_weight, expected_weight,
                "level {} stack_weight",
                expected_depth
            );
        }
    });
    assert_eq!(engine.realm().vm.native_depth, 0);
    assert_eq!(engine.realm().vm.stack_weight, 0);
}

#[test]
fn two_realms_cloned_from_prepared_realm_work_after_rekey() {
    let prepared = Realm::new_for_preinit().expect("prepared realm");
    let intrinsics = prepared.intrinsics;
    let mut first = Realm {
        vm: prepared.vm.clone(),
        intrinsics,
    };
    let mut second = Realm {
        vm: prepared.vm.clone(),
        intrinsics,
    };
    first.rekey();
    second.rekey();
    let source = "let o = {};
        for (let i = 0; i < 200; i++) o['k' + i] = i;
        if (o.k199 !== 199 || o['k' + 7] !== 7) throw new Error('props');
        if (Object.keys(o).length !== 200) throw new Error('keys');
        let m = new Map([['a', 1], ['b', 2]]);
        if (m.get('b') !== 2 || m.size !== 2) throw new Error('map');
        if (Symbol.for('shared') !== Symbol.for('shared')) throw new Error('symbol');
        o.k42";
    let mut host = DefaultHost;
    let first_out = first.eval_value(source, &mut host).expect("first realm");
    let second_out = second.eval_value(source, &mut host).expect("second realm");
    assert_eq!(first_out.as_i32(), Some(42));
    assert_eq!(second_out.as_i32(), Some(42));
}

#[test]
fn cloned_prepared_realm_rekeys_indexed_collection_symbol_and_atom_tables() {
    let prepared = Realm::new_for_preinit().expect("prepared realm");
    let intrinsics = prepared.intrinsics;
    let mut first = Realm {
        vm: prepared.vm.clone(),
        intrinsics,
    };
    let mut second = Realm {
        vm: prepared.vm.clone(),
        intrinsics,
    };
    first.rekey();
    second.rekey();
    let seed = crate::hash::seed();
    assert_ne!(seed, 0);
    assert_eq!(first.vm.atoms.seed_for_test(), seed);
    assert_eq!(second.vm.atoms.seed_for_test(), seed);
    let prototype = first.vm.atoms.find("prototype").expect("bootstrap atom");
    assert_eq!(first.vm.atoms.resolve(prototype), Some("prototype"));
    let source = "let o = {};
        for (let i = 0; i < 300; i++) o['k' + i] = i;
        if (o.k299 !== 299 || Object.keys(o).length !== 300) throw new Error('props');
        const m = new Map();
        for (let i = 0; i < 64; i++) m.set('k' + i, i);
        if (m.get('k63') !== 63 || m.size !== 64) throw new Error('map');
        const s = new Set();
        for (let i = 0; i < 64; i++) s.add('k' + i);
        if (!s.has('k63') || s.size !== 64) throw new Error('set');
        for (let i = 0; i < 64; i++) {
            if (Symbol.for('s' + i) !== Symbol.for('s' + i)) throw new Error('symbol');
        }
        o.k42 + m.get('k42') + (s.has('k42') ? 1 : 0)";
    let mut host = DefaultHost;
    for realm in [&mut first, &mut second] {
        let out = realm.eval_value(source, &mut host).expect("realm");
        assert_eq!(out.as_i32(), Some(85));
    }
}

#[test]
fn preinit_realm_has_no_seeded_collection_tables_before_rekey() {
    let mut realm = Realm::new_for_preinit().expect("preinit realm");
    assert_eq!(realm.vm.heap.strings.seed(), 0);
    assert_eq!(realm.vm.heap.maps.live_len(), 0);
    assert_eq!(realm.vm.heap.sets.live_len(), 0);
    realm.rekey();
    assert_eq!(realm.vm.heap.strings.seed(), crate::hash::seed());
    let mut host = DefaultHost;
    let out = realm
        .eval_value(
            "globalThis.__m = new Map([['a', 1]]); globalThis.__s = new Set(['a']); __m.get('a')",
            &mut host,
        )
        .expect("eval");
    assert_eq!(out.as_i32(), Some(1));
    realm.rekey();
    let again = realm
        .eval_value("__m.get('a') + (__s.has('a') ? 1 : 0)", &mut host)
        .expect("eval after noop rekey");
    assert_eq!(again.as_i32(), Some(2));
}

#[test]
#[should_panic(expected = "preinit VM cannot rekey with live Map tables")]
fn rekey_panics_if_preinit_realm_holds_live_map() {
    let mut realm = Realm::new_for_preinit().expect("preinit realm");
    realm
        .eval_value(
            "globalThis.__m = new Map([['a', 1], ['b', 2], ['c', 3], ['d', 4], ['e', 5]]);",
            &mut DefaultHost,
        )
        .expect("populate preinit map");
    realm.rekey();
}

#[test]
#[should_panic(expected = "preinit VM cannot rekey with live Set tables")]
fn rekey_panics_if_preinit_realm_holds_live_set() {
    let mut realm = Realm::new_for_preinit().expect("preinit realm");
    realm
        .eval_value(
            "globalThis.__s = new Set(['a', 'b', 'c', 'd', 'e']);",
            &mut DefaultHost,
        )
        .expect("populate preinit set");
    realm.rekey();
}
