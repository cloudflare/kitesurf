// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Miri stress scenarios exercising Wind's raw-pointer aliasing and lifetime transitions.
//! Uses a minimal bootstrap realm so GC, eviction, and slab checks run fast under Miri.

use core::num::NonZeroU32;
use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use alloc::string::String;
use alloc::vec::Vec;
use std::{eprintln, thread_local};
#[cfg(all(not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
use alloc::vec;

use crate::error::{ErrorKind, JsError};
use crate::heap::SlabClass;
use crate::host::{CodeStore, HostHandle, HostHooks};
use crate::value::{ChunkId, Value};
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

pub(super) fn mini_vm() -> Vm {
    let mut vm = Vm::new();
    crate::builtins::bootstrap::install(&mut vm, &mut DefaultHost).expect("core realm");
    let atom = vm.intern("gcFull");
    let func = vm.register_native(atom, native_gc_full);
    vm.declare_global(atom, func, true);
    vm
}

pub(super) fn eval_i32(vm: &mut Vm, source: &str) -> i32 {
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

fn resolve_vm() -> (Vm, ResolveHost) {
    let mut vm = mini_vm();
    let callable = vm.alloc_host_object(HostHandle::new(1), true);
    let atom = vm.intern("flip");
    vm.declare_global(atom, callable, true);
    (vm, ResolveHost)
}

#[test]
fn resolve_globals_nested() {
    let (mut nested_vm, mut nested_host) = resolve_vm();
    let nested = catch_unwind(AssertUnwindSafe(|| {
        nested_vm.eval_source(
            "var x = 1; ({ valueOf() { return flip(); } }) + 0",
            &mut nested_host,
        )
    }));
    assert!(nested.is_err());
    assert!(nested_vm.is_poisoned());
    assert!(!nested_vm.globals_by_name());
    assert!(nested_vm.frames.is_empty());

    // The caught panic poisoned that VM, so the rest runs in a fresh one.
    let (mut vm, mut host) = resolve_vm();
    assert_eq!(eval_i32(&mut vm, "20 + 22"), 42);

    let suspended = catch_unwind(AssertUnwindSafe(|| {
        vm.with_suspended_exec_state(|vm| vm.resolve_globals_by_name())
    }));
    assert!(suspended.is_err());
    assert!(!vm.is_poisoned());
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

pub(super) struct MemStore {
    entries: Mutex<HashMap<u32, Vec<u8>>>,
    next: AtomicU32,
}

impl Default for MemStore {
    fn default() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            next: AtomicU32::new(0),
        }
    }
}

impl CodeStore for MemStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let key = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.entries
            .lock()
            .expect("entries")
            .insert(key, bytes.to_vec());
        Some(key)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.entries.lock().expect("entries");
        let Some(bytes) = entries.get(&key) else {
            return false;
        };
        let Some(slice) = bytes.get(offset..offset.saturating_add(len)) else {
            return false;
        };
        out.clear();
        out.extend_from_slice(slice);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        self.entries.lock().expect("entries").remove(&key);
    }
}

#[derive(Default)]
struct StressState {
    ticks: u32,
    cell_moves: u32,
    reg_moves: u32,
    full_every: u32,
    young_every: u32,
    full_at: &'static [u32],
    store: Option<Arc<MemStore>>,
    evict_refused_live: u32,
    evict_succeeded: u32,
}

thread_local! {
    static STATE: RefCell<StressState> = RefCell::new(StressState::default());
}

pub(super) fn reset_stress(
    full_every: u32,
    young_every: u32,
    full_at: &'static [u32],
    store: Option<Arc<MemStore>>,
) {
    STATE.with(|state| {
        *state.borrow_mut() = StressState {
            full_every,
            young_every,
            full_at,
            store,
            ..StressState::default()
        };
    });
}

pub(super) fn stress_counts() -> (u32, u32, u32, u32, u32) {
    STATE.with(|state| {
        let state = state.borrow();
        (
            state.ticks,
            state.cell_moves,
            state.reg_moves,
            state.evict_refused_live,
            state.evict_succeeded,
        )
    })
}

pub(super) fn move_cells(vm: &mut Vm) {
    let old = vm.heap.cells.as_ptr();
    let mut next = Vec::with_capacity(vm.heap.cells.capacity() + 16);
    next.extend_from_slice(&vm.heap.cells);
    vm.heap.cells = next;
    assert_ne!(vm.heap.cells.as_ptr(), old);
    STATE.with(|state| state.borrow_mut().cell_moves += 1);
}

pub(super) fn move_regs(vm: &mut Vm) {
    vm.drop_unused_registers();
    let old = vm.regs.as_ptr();
    let mut next = Vec::with_capacity(vm.regs.len().max(1) + 16);
    next.extend_from_slice(&vm.regs);
    vm.regs = next;
    vm.drop_unused_registers();
    assert_ne!(vm.regs.as_ptr(), old);
    STATE.with(|state| state.borrow_mut().reg_moves += 1);
}

// Miri places each local in a separate allocation, so stack-distance checks would false-trip.
// Resetting stack_base on native re-entry keeps nested callbacks under the recursion guard.
pub(super) fn rebase_stack(vm: &mut Vm) {
    if cfg!(miri) && vm.native_depth > 0 {
        let probe = 0u8;
        vm.stack_base = core::ptr::from_ref(&probe).addr();
    }
}

fn native_tick(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let base = vm.enter_roots();
    vm.root_temp(value);
    let (ticks, full_every, young_every, full_at) = STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.ticks += 1;
        (
            state.ticks,
            state.full_every,
            state.young_every,
            state.full_at,
        )
    });
    move_cells(vm);
    move_regs(vm);
    if (full_every > 0 && ticks % full_every == 0) || full_at.contains(&ticks) {
        vm.collect_garbage(host);
    } else if young_every > 0 && ticks % young_every == 0 {
        vm.collect_young(host);
    }
    let proto = vm.intrinsics.object_proto;
    for i in 0..8 {
        let class = match i % 3 {
            0 => SlabClass::Class0,
            1 => SlabClass::Class1,
            _ => SlabClass::Class2,
        };
        let _ = vm.alloc_ordinary_empty(class, proto);
    }
    rebase_stack(vm);
    vm.exit_roots(base);
    Ok(value)
}

fn native_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(&callee) = args.first() else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "call requires a function",
        ));
    };
    vm.call_value(callee, Value::UNDEFINED, &args[1..], host)
}

fn native_survive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(&callee) = args.first() else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "survive requires a function",
        ));
    };
    let frames_len = vm.frames.len();
    let active = crate::vm::slot::active_snapshot();
    let root_base = vm.enter_roots();
    let result = catch_unwind(AssertUnwindSafe(|| {
        vm.call_value(callee, Value::UNDEFINED, &[], host)
    }));
    vm.exit_roots(root_base);
    match result {
        Err(_) => {
            assert_eq!(vm.frames.len(), frames_len);
            assert_eq!(crate::vm::slot::active_snapshot(), active);
            Ok(Value::from_i32(1))
        }
        Ok(result) => result.map(|_| Value::from_i32(0)),
    }
}

fn native_boom(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    panic!("stress host boom")
}

fn native_evict_all(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let store = STATE.with(|state| state.borrow().store.clone());
    let Some(store) = store else {
        return Ok(Value::from_i32(0));
    };
    let count = vm.chunks.len() as u32;
    let mut evicted_count = 0;
    for raw in 1..=count {
        let chunk = ChunkId::new(NonZeroU32::new(raw).expect("nonzero"));
        let is_live = vm.frames.iter().any(|fr| fr.chunk() == chunk);
        let evicted = vm.evict_chunk(chunk, store.as_ref())?;
        if is_live {
            assert!(!evicted);
            STATE.with(|state| state.borrow_mut().evict_refused_live += 1);
        } else if evicted {
            STATE.with(|state| state.borrow_mut().evict_succeeded += 1);
            evicted_count += 1;
        }
    }
    Ok(Value::from_i32(evicted_count))
}

fn native_evict(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(id) = args.first().and_then(|value| value.as_object()) else {
        return Ok(Value::FALSE);
    };
    let Some(chunk) = crate::vm::upvalue::closure_chunk_of_id(vm, id) else {
        return Ok(Value::FALSE);
    };
    let store = STATE.with(|state| state.borrow().store.clone());
    let Some(store) = store else {
        return Ok(Value::FALSE);
    };
    let is_live = vm.frames.iter().any(|fr| fr.chunk() == chunk);
    let evicted = vm.evict_chunk(chunk, store.as_ref())?;
    if is_live {
        assert!(!evicted);
        STATE.with(|state| state.borrow_mut().evict_refused_live += 1);
    } else if evicted {
        STATE.with(|state| state.borrow_mut().evict_succeeded += 1);
    }
    Ok(if evicted { Value::TRUE } else { Value::FALSE })
}

fn native_suspend(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let store = STATE.with(|state| state.borrow().store.clone());
    vm.with_suspended_exec_state(|vm| -> Result<Value, JsError> {
        assert!(vm.frames.is_empty());
        assert!(vm.regs.is_empty());
        if let Some(store) = store.as_ref() {
            for raw in 1..=vm.chunks.len() as u32 {
                let chunk = ChunkId::new(NonZeroU32::new(raw).expect("nonzero"));
                assert!(!vm.evict_chunk(chunk, store.as_ref())?);
            }
        }
        let value = vm.eval_source(
            "const deep = (n) => { const a = n, b = n + 1, c = n + 2, d = n + 3; return n === 0 ? 0 : deep(n - 1) + (a + b + c + d - 4 * n - 6) + 1; }; deep(40)",
            host,
        )?;
        vm.collect_garbage(host);
        Ok(value)
    })
}

fn native_suspend_boom(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let store = STATE.with(|state| state.borrow().store.clone());
    let frames_len = vm.frames.len();
    let roots_len = vm.heap.roots.len();
    let active = crate::vm::slot::active_snapshot();
    let result = catch_unwind(AssertUnwindSafe(|| {
        vm.with_suspended_exec_state(|vm| {
            assert!(vm.frames.is_empty());
            assert!(vm.regs.is_empty());
            if let Some(store) = store.as_ref() {
                for raw in 1..=vm.chunks.len() as u32 {
                    let chunk = ChunkId::new(NonZeroU32::new(raw).expect("nonzero"));
                    assert!(!vm.evict_chunk(chunk, store.as_ref()).expect("evict"));
                }
            }
            let _ = vm
                .eval_source(
                    "const deep = (n) => { const a = n, b = n + 1, c = n + 2, d = n + 3; return n === 0 ? 0 : deep(n - 1) + (a + b + c + d - 4 * n - 6) + 1; }; deep(20)",
                    host,
                )
                .expect("eval");
            panic!("suspend boom");
        });
    }));
    assert!(result.is_err());
    assert_eq!(vm.suspended_exec_depth, 0);
    assert_eq!(vm.frames.len(), frames_len);
    assert_eq!(vm.heap.roots.len(), roots_len);
    assert_eq!(crate::vm::slot::active_snapshot(), active);
    Ok(Value::from_i32(-1))
}

fn declare_native(vm: &mut Vm, name: &str, func: crate::vm::NativeFnPtr) {
    let atom = vm.intern(name);
    let value = vm.register_native(atom, func);
    vm.declare_global(atom, value, true);
}

pub(super) fn install_stress_natives(vm: &mut Vm) {
    declare_native(vm, "tick", native_tick);
    declare_native(vm, "call", native_call);
    declare_native(vm, "survive", native_survive);
    declare_native(vm, "boom", native_boom);
    declare_native(vm, "evictAll", native_evict_all);
    declare_native(vm, "evict", native_evict);
    declare_native(vm, "suspend", native_suspend);
    declare_native(vm, "suspendBoom", native_suspend_boom);
}

pub(super) fn eval_str_vm(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: &str) -> String {
    let value = vm
        .eval_source(source, host)
        .unwrap_or_else(|error| panic!("eval failed for {source:?}: {error}"));
    let text = crate::vm::ops::to_string_value_with_host(vm, host, value).expect("to_string");
    let id = text.as_string().expect("string value");
    vm.heap.strings.to_rust_string_lossy(id)
}

#[cfg(all(not(target_arch = "wasm32"), not(feature = "gc_zeal")))]
pub(super) fn with_armed_table<T>(vm: &mut Vm, run: impl FnOnce(&mut Vm) -> T) -> T {
    let _guard = super::ForceMoveGuard::enable();
    let real = core::mem::take(&mut vm.heap.written);
    vm.heap.written = vec![crate::value::ObjectId::from_raw(1024).expect("id"); 32_768];
    vm.heap.reset_room_request();
    let before = vm.heap.cells.as_ptr();
    let result = run(vm);
    assert_ne!(vm.heap.cells.as_ptr(), before);
    let added = vm.heap.written.split_off(32_768);
    vm.heap.written = real;
    vm.heap.written.extend(added);
    result
}
