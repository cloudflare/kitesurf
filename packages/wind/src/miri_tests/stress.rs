// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Miri stress scenarios exercising Wind's raw-pointer aliasing and lifetime transitions.
//! Uses a minimal bootstrap realm so GC, eviction, and slab checks run fast under Miri.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

use crate::error::JsError;
use crate::host::{HostHandle, HostHooks};
use crate::value::Value;
use crate::{DefaultHost, Vm};

fn native_gc_full(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

fn mini_vm() -> Vm {
    let mut vm = Vm::new();
    crate::builtins::bootstrap::install(&mut vm, &mut DefaultHost).expect("core realm");
    let atom = vm.intern("gcFull");
    let func = vm.register_native(atom, native_gc_full);
    vm.declare_global(atom, func, true);
    vm
}

fn eval_i32(vm: &mut Vm, source: &str) -> i32 {
    let value = vm
        .eval_source(source, &mut DefaultHost)
        .unwrap_or_else(|error| panic!("eval failed for {source:?}: {error}"));
    value
        .as_i32()
        .unwrap_or_else(|| panic!("expected i32 for {source:?}, got {value:?}"))
}

#[test]
fn upvals_alias() {
    let start = Instant::now();
    let mut vm = mini_vm();
    eprintln!("upvals_alias: setup {:?}", start.elapsed());

    // Each case uses a fresh function so sibling slab writes happen before first read.
    // That prevents Miri's first-touch exposed-tag collapse from hiding aliasing UB.
    let cases = [
        (
            "one_read",
            "(() => { let x = 41; return function () { const g = () => x; return x + (g ? 1 : 0); }; })()()",
            42,
        ),
        (
            "one_write",
            "(() => { let y = 1; return function () { const g = () => y; y = 7; return g(); }; })()()",
            7,
        ),
        (
            "two_cap",
            "(() => { let a = 10, b = 20; return function () { const g = () => a + b; return a + b + g(); }; })()()",
            60,
        ),
        (
            "three_cap",
            "(() => { let a = 1, b = 2, c = 3; return function () { const g = () => a + b + c; return a + b + c + g(); }; })()()",
            12,
        ),
        (
            "four_cap",
            "(() => { let a = 1, b = 2, c = 3, d = 4; return function () { const g = () => a + b + c + d; return a + b + c + d + g(); }; })()()",
            20,
        ),
        (
            "five_cap",
            "(() => { let a = 1, b = 2, c = 3, d = 4, e = 5; return function () { const g = () => a + b + c + d + e; return a + b + c + d + e + g(); }; })()()",
            30,
        ),
        (
            "six_cap_large",
            "(() => { let a = 1, b = 2, c = 3, d = 4, e = 5, f = 6; return function () { const g = () => a + b + c + d + e + f; return a + b + c + d + e + f + g(); }; })()()",
            42,
        ),
    ];
    for (label, source, expected) in cases {
        assert_eq!(eval_i32(&mut vm, source), expected, "{label}");
        eprintln!("upvals_alias: {label} {:?}", start.elapsed());
    }

    // Allocate >64 sibling closures and drop them before full GC so free and trim run.
    // Chunk 0 stays live for the outer frame while chunk 1 empties and triggers relinking.
    let gc_before = vm.heap.gc_count();
    let sweep = eval_i32(
        &mut vm,
        "var last;
        function junk() {
            for (let i = 0; i < 70; i++) {
                const t = i;
                last = () => t;
            }
            last = 0;
        }
        (() => {
            let z = 9;
            return function () {
                junk();
                gcFull();
                return z;
            };
        })()()",
    );
    assert_eq!(sweep, 9);
    assert!(vm.heap.gc_count() > gc_before);
    eprintln!("upvals_alias: sweep_trim {:?}", start.elapsed());

    // Check saved caller ACTIVE_UPVALS, cached CtorEntry, FieldInitEntry, and getters.
    // Each path reuses an exposed slab pointer after a sibling closure writes the chunk.
    let caller_and_caches = [
        (
            "caller_list",
            "function helper() { let w = 1; return (() => w)(); }
            (() => { let q = 5; return function () { helper(); return q; }; })()()",
            5,
        ),
        (
            "ctor_entry",
            "var K = (() => {
                let cap = 13;
                return class {
                    constructor(r) {
                        if (r) this.v = cap;
                    }
                };
            })();
            for (let i = 0; i < 10; i++) new K(0);
            helper();
            new K(1).v",
            13,
        ),
        (
            "field_init_entry",
            "var F = (() => {
                let cap = 17;
                return class {
                    v = (() => { helper(); return cap; })();
                };
            })();
            for (let i = 0; i < 4; i++) new F();
            new F().v",
            17,
        ),
        (
            "getter_capture",
            "var G = (() => {
                let cap = 23;
                return {
                    get v() {
                        const g = () => cap;
                        return cap + (g ? 0 : 1);
                    }
                };
            })();
            G.v + G.v",
            46,
        ),
    ];
    for (label, source, expected) in caller_and_caches {
        assert_eq!(eval_i32(&mut vm, source), expected, "{label}");
        eprintln!("upvals_alias: {label} {:?}", start.elapsed());
    }
}

struct ResolveHost;

impl HostHooks<Vm> for ResolveHost {
    fn host_call(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        vm.resolve_globals_by_name();
        Ok(Value::from_i32(100))
    }
}

#[test]
fn resolve_globals_nested() {
    let mut vm = mini_vm();
    let callable = vm.alloc_host_object(HostHandle::new(1), true);
    let atom = vm.intern("flip");
    vm.declare_global(atom, callable, true);
    let mut host = ResolveHost;

    let nested = catch_unwind(AssertUnwindSafe(|| {
        vm.eval_source(
            "var x = 1; ({ valueOf() { return flip(); } }) + 0",
            &mut host,
        )
    }));
    assert!(nested.is_err());
    assert!(!vm.globals_by_name());
    assert!(vm.frames.is_empty());
    assert_eq!(eval_i32(&mut vm, "20 + 22"), 42);

    let suspended = catch_unwind(AssertUnwindSafe(|| {
        vm.with_suspended_exec_state(|vm| vm.resolve_globals_by_name())
    }));
    assert!(suspended.is_err());
    assert!(!vm.globals_by_name());
    assert_eq!(vm.suspended_exec_depth, 0);

    vm.resolve_globals_by_name();
    assert!(vm.globals_by_name());

    let got = vm
        .eval_source(
            "var x = 1; var r = ({ valueOf() { return flip(); } }) + 0; r + x",
            &mut host,
        )
        .expect("eval");
    assert_eq!(got.as_i32(), Some(101));

    let got = vm
        .eval_source(
            "var gx = 1, gy = 2;
            function outer(go) {
                gx = gx + 1;
                let r = go ? ({ valueOf() { return flip(); } }) + 0 : 0;
                gy = gy + gx;
                return r + gx + gy;
            }
            outer(false) + outer(true) + outer(false)",
            &mut host,
        )
        .expect("eval");
    assert_eq!(got.as_i32(), Some(131));
}
