// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests and negative controls for Layer 1 host-bridge security invariants.

use crate::js::wind_bridge::security::{
    KEY_FLAG_BLOCKED, KEY_FLAG_READONLY, KEY_INTERN_LIMIT, RealmPrng, RealmState,
    check_call_args_len, check_string_units, csprng_u64, host_key_flags, is_blocked_host_key,
    is_blocked_host_key_utf16, is_blocked_symbol_key, is_readonly_host_key,
};
use crate::js::wind_eval::{DEFAULT_MICROTASK_STEPS, EvalBudget, RealmKind, WindEvalContext};
use wind::atom::Atom;
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHandle, HostHooks};
use wind::value::Value;
use wind::vm::Vm;

#[test]
fn sec_9_01_blocks_internal_host_keys_and_symbols() {
    // Same table as packages/dom-shim/test/window-internal-keys.test.ts.
    let cases: [(&str, bool, bool); 29] = [
        ("__ks_import", false, true),
        ("__ks_resolve_import_map", false, true),
        ("__ks_import_0", false, false),
        ("__ks_import_42", false, false),
        ("__ks_import_deadbeef", false, false),
        ("__ks_import_DEADBEEF", false, false),
        ("__ks_import_0a1B2c3D", false, false),
        ("document", false, false),
        ("window", false, false),
        ("fetch", false, false),
        ("Reflect", false, false),
        ("Proxy", false, false),
        ("__proto__", false, false),
        ("_ks_user", false, false),
        ("ks_data", false, false),
        ("__ks_import_", true, false),
        ("__ks_import_map", true, false),
        ("__ks_import_meta", true, false),
        ("__ks_import_here", true, false),
        ("__ks_import_123g", true, false),
        ("__ks_import_12_3", true, false),
        ("__ks_eval_page", true, false),
        ("__ks_init_host_hooks", true, false),
        ("__KS_import", true, false),
        ("__KS_hook", true, false),
        ("__Ks_import", true, false),
        ("__Ks_internal", true, false),
        ("__memprof", true, false),
        ("__memprofDump", true, false),
    ];
    for (key, blocked, readonly) in cases {
        assert_eq!(
            is_blocked_host_key(key),
            blocked,
            "blocked mismatch for {key}"
        );
        assert_eq!(
            is_readonly_host_key(key),
            readonly,
            "readonly mismatch for {key}"
        );
        let expected_flags = if blocked {
            KEY_FLAG_BLOCKED
        } else if readonly {
            KEY_FLAG_READONLY
        } else {
            0
        };
        assert_eq!(
            host_key_flags(key),
            expected_flags,
            "flags mismatch for {key}"
        );
    }
    let blocked_wide: Vec<u16> = "__ks_\u{1f680}".encode_utf16().collect();
    let allowed_wide: Vec<u16> = "page_\u{1f680}".encode_utf16().collect();
    assert!(is_blocked_host_key_utf16(&blocked_wide));
    assert!(!is_blocked_host_key_utf16(&allowed_wide));
    for sym in [
        "kitesurf.internals",
        "kitesurf.bridge.pageProxies",
        "kitesurf.anything",
    ] {
        assert!(is_blocked_symbol_key(sym), "expected {sym} to be blocked");
    }
    for sym in ["user.symbol", "Symbol.iterator", "my.kitesurf.key"] {
        assert!(!is_blocked_symbol_key(sym), "expected {sym} to be allowed");
    }
}

#[test]
fn sec_9_02_and_9_04_wind_realm_retains_own_reflect_proxy_and_code_gen_intrinsics() {
    let mut engine = wind::Engine::new().expect("engine");
    let ok = engine
        .eval_script(
            "(function() { \
              const r = Reflect.get({ a: 7 }, 'a'); \
              const p = new Proxy({ b: 3 }, { get(t, k) { return t[k] * 2; } }); \
              const af = Object.getPrototypeOf(async function(){}).constructor; \
              const gf = Object.getPrototypeOf(function*(){}).constructor; \
              return r === 7 && p.b === 6 && typeof af === 'function' && typeof gf === 'function'; \
            })()",
        )
        .expect("eval");
    assert_eq!(ok, "true");
}

#[test]
fn sec_9_03_rooted_host_objects_survive_forced_gc_while_unrooted_collect() {
    let mut engine = wind::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let rooted_wrapper = vm.alloc_host_object(wind::host::HostHandle::new(77), false);
    let rooted_id = rooted_wrapper.as_object().expect("host object");
    let unrooted_wrapper = vm.alloc_host_object(wind::host::HostHandle::new(88), false);
    let unrooted_id = unrooted_wrapper.as_object().expect("unrooted host object");
    let base = vm.enter_roots();
    vm.root_temp(rooted_wrapper);
    let _ = vm.collect_garbage(&mut wind::DefaultHost);
    assert!(vm.heap.is_live(rooted_id));
    assert_eq!(vm.heap.kind_of(rooted_id), wind::heap::ObjectKind::Host);
    assert_eq!(vm.heap.header(rooted_id).host_handle().raw(), 77);
    assert!(!vm.heap.is_live(unrooted_id));
    vm.exit_roots(base);
}

#[test]
fn sec_10_04_per_realm_prng_is_isolated_and_seeds_from_csprng() {
    let mut realm_a = RealmPrng::from_entropy().expect("realm A entropy");
    let mut realm_b = RealmPrng::from_entropy().expect("realm B entropy");
    let mut realm_b_clone = realm_b.clone();

    let mut a_draws = Vec::new();
    for _ in 0..8 {
        let value = realm_a.next_f64();
        assert!((0.0..1.0).contains(&value));
        a_draws.push(value.to_bits());
    }
    let b_draws: Vec<u64> = (0..8).map(|_| realm_b.next_f64().to_bits()).collect();
    let b_clone_draws: Vec<u64> = (0..8).map(|_| realm_b_clone.next_f64().to_bits()).collect();
    assert_ne!(
        a_draws, b_draws,
        "independent realms must not share PRNG stream"
    );
    assert_eq!(
        b_draws, b_clone_draws,
        "stepping realm A must not perturb realm B"
    );

    let seed_1 = csprng_u64().expect("csprng seed 1");
    let seed_2 = csprng_u64().expect("csprng seed 2");
    assert_ne!(seed_1, seed_2, "CSPRNG hash seeds must not repeat");
}

#[test]
fn sec_9_08_and_9_09_crossing_budgets_and_realm_state() {
    assert!(RealmState::Active.is_active());
    assert!(!RealmState::Disposed.is_active());
    assert!(!RealmState::Poisoned.is_active());
    let mut ctx = WindEvalContext::new().expect("context");
    ctx.vm_mut().heap.set_string_max_units(11);
    assert!(check_string_units(ctx.vm(), 11).is_ok());
    assert!(check_string_units(ctx.vm(), 12).is_err());
    assert!(check_call_args_len(u32::from(u16::MAX)).is_ok());
    let error = check_call_args_len(u32::from(u16::MAX) + 1).expect_err("too many args");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "Maximum call stack size exceeded");
    assert!(check_call_args_len(65_537).is_err());
    assert_eq!(KEY_INTERN_LIMIT, 4096);
}

fn probe_crossing(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let len = match args.first().and_then(|value| value.as_string()) {
        Some(id) => vm.heap.string_len(id) as usize,
        None => vm.heap.string_max_units() as usize + 1,
    };
    check_string_units(vm, len)?;
    Ok(Value::from_i32(len as i32))
}

struct OverHost;

impl HostHooks<Vm> for OverHost {
    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        _key: Atom,
    ) -> Result<Value, JsError> {
        check_string_units(vm, vm.heap.string_max_units() as usize + 1)?;
        Ok(Value::UNDEFINED)
    }
}

#[test]
fn sec_9_08_bridge_string_at_cap_crosses_complete() {
    let mut ctx = WindEvalContext::new().expect("context");
    ctx.vm_mut().heap.set_string_max_units(11);
    let id = ctx.vm_mut().heap.alloc_latin1(&[b'a'; 11]);
    let at_limit = Value::from_string(id);
    ctx.register_global("atLimit", at_limit);
    ctx.register_native_global("send", probe_crossing);
    let ok = ctx
        .eval_script("send(atLimit) === 11 && atLimit.length === 11")
        .expect("at-cap crossing completes");
    assert_eq!(ok.as_bool(), Some(true));
}

fn assert_over_cap_catchable<H: HostHooks<Vm>>(mut ctx: WindEvalContext<H>, script: &str) {
    ctx.vm_mut().heap.set_string_max_units(64);
    let caught = ctx
        .eval_script(script)
        .expect("over-cap crossing is catchable");
    assert_eq!(
        ctx.value_to_string(caught).expect("text"),
        "RangeError:Invalid string length|true"
    );
    assert_eq!(ctx.vm().termination_reason(), None);
    let next = ctx
        .eval_script("1 + 1")
        .expect("next evaluation after catch");
    assert_eq!(next.as_i32(), Some(2));
}

#[test]
fn sec_9_08_bridge_string_over_cap_throws_catchable_range_error() {
    let mut wind_to_v8 = WindEvalContext::new().expect("context");
    wind_to_v8.register_native_global("send", probe_crossing);
    assert_over_cap_catchable(
        wind_to_v8,
        "var caught = false, after = false; try { send(0); } catch (e) { caught = e.name + ':' + e.message; } after = true; caught + '|' + after",
    );
    let mut v8_to_wind = WindEvalContext::with_host(OverHost, RealmKind::Page).expect("context");
    v8_to_wind.register_host_global("doc", HostHandle::new(1), false);
    assert_over_cap_catchable(
        v8_to_wind,
        "var caught = false, after = false; try { doc.over; } catch (e) { caught = e.name + ':' + e.message; } after = true; caught + '|' + after",
    );
}

#[test]
fn sec_9_08_oversized_crossing_is_catchable_with_finite_budget() {
    let mut ctx = WindEvalContext::new().expect("context");
    ctx.vm_mut().heap.set_string_max_units(64);
    ctx.register_native_global("send", probe_crossing);
    ctx.set_budget(EvalBudget::limited(1_000, DEFAULT_MICROTASK_STEPS));
    let caught = ctx
        .eval_script(
            "var log = ''; \
             Promise.resolve().then(() => { log += 'then;'; }); \
             try { send(0); log += 'after;'; } catch (e) { log += 'catch;'; } \
             finally { log += 'finally;'; } log",
        )
        .expect("catchable crossing");
    assert_eq!(ctx.value_to_string(caught).expect("text"), "catch;finally;");
    assert_eq!(ctx.vm().termination_reason(), None);
    let next = ctx
        .eval_script("log + '|' + (1 + 1)")
        .expect("next evaluation");
    assert_eq!(
        ctx.value_to_string(next).expect("text"),
        "catch;finally;then;|2"
    );
    let loop_err = ctx
        .eval_script("while (true) {}")
        .expect_err("finite budget");
    assert_eq!(loop_err.message, wind::vm::FUEL_EXHAUSTED_MESSAGE);
}
