// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Full-engine Miri stress scenarios covering callbacks, Proxy, TypedArray, generators, and async.
//! Uses one shared Engine per test with fixed tick GC points to stay fast under Miri.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::Value;
use crate::{DefaultHost, Engine, Vm};

use super::eval_str;
use super::stress::{MemStore, install_stress_natives, reset_stress, stress_counts};

fn native_drain_jobs(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let steps = crate::builtins::promise::drain_microtasks(vm, host, 1024)?;
    Ok(Value::from_i32(steps as i32))
}

fn native_drain_boom(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let frames_len = vm.frames.len();
    let roots_len = vm.heap.roots.len();
    let active = crate::vm::slot::active_snapshot();
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        crate::builtins::promise::drain_microtasks(vm, host, 1024)
    }));
    assert!(outcome.is_err());
    assert_eq!(vm.frames.len(), frames_len);
    assert_eq!(vm.heap.roots.len(), roots_len);
    assert_eq!(crate::vm::slot::active_snapshot(), active);
    Ok(Value::from_i32(1))
}

fn declare_native(vm: &mut Vm, name: &str, func: crate::vm::NativeFnPtr) {
    let atom = vm.intern(name);
    let value = vm.register_native(atom, func);
    vm.declare_global(atom, value, true);
}

#[test]
fn full_callbacks() {
    let mut engine = Engine::new().expect("engine");
    install_stress_natives(&mut engine.realm_mut().vm);
    reset_stress(0, 0, &[4, 12, 20], None);
    let gc_before = engine.realm().vm.heap.gc_count();

    assert_eq!(
        eval_str(
            &mut engine,
            "[5, 3, 9, 1, 7].sort((a, b) => tick(a - b)).join()"
        ),
        "1,3,5,7,9"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "[1, 2, 3].map(x => tick(x) * 2).filter(x => tick(x) > 2).reduce((a, b) => tick(a + b), 0)"
        ),
        "10"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "let fe = 0; [1, 2, 3].forEach(x => { fe += tick(x); }); fe"
        ),
        "6"
    );
    assert_eq!(
        eval_str(&mut engine, "'abc'.replace(/b/, m => tick(m + '!'))"),
        "ab!c"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            r#"const p = new Proxy({ a: 1 }, { get(t, k, r) { return tick(Reflect.get(t, k, r)); }, set(t, k, v) { return Reflect.set(t, k, tick(v)); }, has(t, k) { return tick(k in t); } }); p.a = p.a + 4; [p.a, 'a' in p, 'z' in p].join()"#
        ),
        "5,true,false"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "new Proxy(function (a) { return a + 1; }, { apply(t, th, args) { return tick(t(...args)); } })(4)"
        ),
        "5"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            r#"let pt = ''; const tp = new Proxy({}, { get() { tick(0); throw 'p'; } }); try { pt += tp.x; } catch (e) { pt += 'caught:' + e; } finally { pt += ':fin'; } pt"#
        ),
        "caught:p:fin"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "const ta = new Int32Array(4); ta[0] = 11; const before = ta[0]; ta[1] = { valueOf() { ta.buffer.transfer(); return tick(5); } }; [before, ta.length, String(ta[0])].join()"
        ),
        "11,0,undefined"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "const m = [3, 1, 2]; m.sort((a, b) => { m.length = 0; return tick(a - b); }); m.join()"
        ),
        "1,2,3"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "new Function('a', 'b', 'return a + b + tick(1)')(20, 21)"
        ),
        "42"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "(function (a, ...r) { return tick(a) + r[0] + r[1] + arguments.length; })(10, ...[20, 30])"
        ),
        "63"
    );

    let (ticks, cell_moves, reg_moves, _, _) = stress_counts();
    assert!(ticks >= 20);
    assert!(cell_moves >= 20);
    assert!(reg_moves >= 20);
    assert!(engine.realm().vm.heap.gc_count() > gc_before);
}

fn generators_engine(store: Arc<MemStore>, full_at: &'static [u32]) -> Engine {
    let mut engine = Engine::new().expect("engine");
    {
        let vm = &mut engine.realm_mut().vm;
        vm.set_code_store(store.clone());
        install_stress_natives(vm);
        declare_native(vm, "drainJobs", native_drain_jobs);
        declare_native(vm, "drainBoom", native_drain_boom);
    }
    reset_stress(0, 0, full_at, Some(store));
    engine
}

fn generators_engine_from(
    snapshot: &crate::realm::RealmSnapshot,
    store: Arc<MemStore>,
    full_at: &'static [u32],
) -> Engine {
    let mut engine = Engine::from_snapshot(snapshot);
    {
        let vm = &mut engine.realm_mut().vm;
        vm.set_code_store(store.clone());
        install_stress_natives(vm);
        declare_native(vm, "drainJobs", native_drain_jobs);
        declare_native(vm, "drainBoom", native_drain_boom);
    }
    reset_stress(0, 0, full_at, Some(store));
    engine
}

fn eval_poisoned(engine: &mut Engine, source: &str) {
    let err = engine
        .eval_script(source)
        .expect_err("a poisoned engine must refuse the script");
    assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
    assert!(engine.realm().vm.is_poisoned());
}

#[test]
fn full_generators() {
    let store = Arc::new(MemStore::default());
    let mut engine = generators_engine(store.clone(), &[5, 14, 24]);
    let gc_before = engine.realm().vm.heap.gc_count();

    assert_eq!(
        eval_str(
            &mut engine,
            "function* seq(n) { let acc = 1; const sc = v => acc * v; for (let i = 1; i <= n; i++) { yield sc(i); acc += 1; } } let s = 0; for (const v of seq(4)) s += tick(v); s"
        ),
        "30"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "let n = 0; for (const a of seq(2)) for (const b of seq(2)) n += tick(a * b); n"
        ),
        "25"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "let t = 0; for (const v of seq(3)) { if (v === 4) evict(seq); t += v; } t"
        ),
        "14"
    );
    assert!(engine.realm().vm.chunks.evictions() > 0);
    assert_eq!(
        eval_str(
            &mut engine,
            "let log = ''; function* fin() { try { yield 1; yield 2; } finally { log += tick('f'); } } try { for (const v of fin()) if (v === 1) throw 'x'; } catch (e) { log += e; } log"
        ),
        "fx"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "function* ctrl() { try { yield 10; yield 20; } catch (e) { return e; } } const g1 = ctrl(); g1.next(); const r1 = g1.return(77).value; const g2 = ctrl(); g2.next(); const r2 = g2.throw('err').value; r1 + ':' + r2"
        ),
        "77:err"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "function* og() { yield* seq(2); yield tick(9); } [...og()].join()"
        ),
        "1,4,9"
    );
    assert_eq!(
        eval_str(
            &mut engine,
            "async function af(k) { let r = 0; for (let i = 0; i < k; i++) r += await tick(i); return r; } var afRes = -1; af(4).then(v => { afRes = v; }); 0"
        ),
        "0"
    );
    assert_eq!(eval_str(&mut engine, "afRes"), "6");
    assert_eq!(
        eval_str(
            &mut engine,
            "async function* ag() { yield 1; yield tick(2); } var agRes = -1; (async () => { let s = 0; for await (const v of ag()) s += v; agRes = s; })(); 0"
        ),
        "0"
    );
    assert_eq!(eval_str(&mut engine, "agRes"), "3");
    let (ticks, cell_moves, reg_moves, _, _) = stress_counts();
    assert!(ticks > 0);
    assert!(cell_moves > 0);
    assert!(reg_moves > 0);
    assert!(engine.realm().vm.heap.gc_count() > gc_before);
}

#[test]
fn full_generator_panics() {
    // One snapshot avoids running two full realm bootstraps inside a single Miri test.
    // Each caught host panic poisons its engine, so every panic site clones a fresh one.
    let store = Arc::new(MemStore::default());
    let snapshot = crate::realm::RealmSnapshot::build().expect("snapshot");
    let mut engine = generators_engine_from(&snapshot, store.clone(), &[5, 14, 24]);
    eval_poisoned(
        &mut engine,
        "function* pg(x = boom()) { yield x; } survive(() => pg())",
    );
    assert!(engine.realm().vm.frames.is_empty());

    let mut engine = generators_engine_from(&snapshot, store.clone(), &[5, 14, 24]);
    eval_poisoned(
        &mut engine,
        "function* bg() { boom(); yield 1; } survive(() => bg().next())",
    );
    assert!(engine.realm().vm.frames.is_empty());

    let mut engine = generators_engine_from(&snapshot, store, &[5, 14, 24]);
    eval_poisoned(
        &mut engine,
        "function* ig() { boom(); yield 1; } function* og() { yield* ig(); } survive(() => og().next())",
    );
    assert!(engine.realm().vm.frames.is_empty());
}

#[test]
fn full_microtask_panics() {
    // Split from `full_generator_panics` so each Miri target stays well below the 600s limit.
    // One snapshot serves all three engines without paying a second full realm bootstrap.
    let store = Arc::new(MemStore::default());
    let snapshot = crate::realm::RealmSnapshot::build().expect("snapshot");
    let mut engine = generators_engine_from(&snapshot, store.clone(), &[5, 14, 24]);
    assert_eq!(
        eval_str(
            &mut engine,
            "function* seq(n) { let acc = 1; const sc = v => acc * v; for (let i = 1; i <= n; i++) { yield sc(i); acc += 1; } } let s = 0; for (const v of seq(4)) s += tick(v); s"
        ),
        "30"
    );
    assert_eq!(eval_str(&mut engine, "[...seq(2)].join()"), "1,4");
    eval_poisoned(
        &mut engine,
        "function microPanicSite() { const keep = 40; Promise.resolve().then(() => boom()); const hit = drainBoom(); let after = 0; Promise.resolve(2).then(v => { after = v; }); drainJobs(); return keep + hit + after; } microPanicSite()",
    );
    assert!(engine.realm().vm.frames.is_empty());

    let mut engine = generators_engine_from(&snapshot, store.clone(), &[5, 14, 24]);
    let _ = engine
        .realm_mut()
        .vm
        .eval_source("Promise.resolve().then(() => boom()); 0", &mut DefaultHost)
        .expect("queue");
    let roots_before = engine.realm().vm.heap.roots.len();
    let active_before = crate::vm::slot::active_snapshot();
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        crate::builtins::promise::drain_microtasks(
            &mut engine.realm_mut().vm,
            &mut DefaultHost,
            1024,
        )
    }));
    assert!(outcome.is_err());
    assert!(engine.realm().vm.frames.is_empty());
    assert_eq!(engine.realm().vm.heap.roots.len(), roots_before);
    assert_eq!(crate::vm::slot::active_snapshot(), active_before);
    assert!(engine.realm().vm.is_poisoned());
    let after_script = "let afterTop = 0; Promise.resolve(99).then(v => { afterTop = v; }); 0";
    eval_poisoned(&mut engine, after_script);

    // The follow-up scripts need an engine that was not poisoned by the caught panic.
    // Cloning the same snapshot verifies normal microtask draining after the panic cases.
    let mut engine = generators_engine_from(&snapshot, store, &[1]);
    let gc_before = engine.realm().vm.heap.gc_count();
    assert_eq!(eval_str(&mut engine, after_script), "0");
    assert_eq!(eval_str(&mut engine, "afterTop"), "99");
    assert_eq!(
        eval_str(
            &mut engine,
            "var activeDrain = (() => { let cap = 30; return function () { const tag = 'const-ok'; let seen = 0; Promise.resolve(12).then(v => { seen = tick(v); cap += 5; }); drainJobs(); return tag + ':' + cap + ':' + seen; }; })(); activeDrain()"
        ),
        "const-ok:35:12"
    );

    let (ticks, cell_moves, reg_moves, _, _) = stress_counts();
    assert!(ticks > 0);
    assert!(cell_moves > 0);
    assert!(reg_moves > 0);
    assert!(engine.realm().vm.heap.gc_count() > gc_before);
}
