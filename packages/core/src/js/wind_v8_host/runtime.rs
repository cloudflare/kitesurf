// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The wasm32 Wind runtime: page and frame realms bound to the V8 host, CDP eval/call with
//! promise awaiting, rejections, code store, and GC stats.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::panic::AssertUnwindSafe;

use js_sys::{Array, Function, Object, Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wind::compiler::evict_chunk;
use wind::error::ErrorKind;
use wind::host::CodeStore as SwapStore;
use wind::value::{ChunkId, Value};
use wind::vm::Vm;

use super::backend::V8Host;
use super::handles::{SharedRef, VmLease, VmSwap, discard_parked_vm, with_active_vm};
use super::realm::{
    RealmHandle, V8Realm, build_realm, convert_in, convert_out, drain_in, eval_source_in,
    marshal_in, with_realm,
};
use crate::js::wind_bridge::WindBridgeHost;

pub(crate) use super::error::{RuntimeError, error_to_js};

#[derive(Clone, Debug)]
enum RealmKey {
    Page,
    Frame(String),
}

struct FrameRealm {
    window: JsValue,
    realm: RealmHandle,
}

#[derive(Default)]
struct CycleState {
    runs: u64,
    dead: u64,
    skipped: u64,
    last_alloc: Option<u64>,
    last_ms: f64,
}

pub(crate) struct V8Runtime {
    page: RealmHandle,
    frames: HashMap<String, FrameRealm>,
    store: StoreBridge,
    cycle: CycleState,
}

/// Removes Wind's shadowing `queueMicrotask` binding so the V8 global resolves it.
fn drop_wind_queue_microtask(vm: &mut Vm) {
    let atom = vm.atoms.intern("queueMicrotask");
    let Some(slot) = vm.global_index.remove(&atom) else {
        return;
    };
    vm.globals.swap_remove(slot as usize);
    if let Some(moved) = vm.globals.get(slot as usize) {
        vm.global_index.insert(moved.atom, slot);
    }
}

impl V8Runtime {
    fn new() -> Result<Self, RuntimeError> {
        let target: JsValue = js_sys::global().into();
        let page = build_realm(target)?;
        with_active_vm(&page.shared, (), |vm| {
            drop_wind_queue_microtask(vm);
            vm.pin_bootstrap_atoms();
        });
        Ok(Self {
            page,
            frames: HashMap::new(),
            store: StoreBridge::default(),
            cycle: CycleState::default(),
        })
    }

    fn ensure_frame_handle(
        &mut self,
        frame_id: &str,
        window: &JsValue,
    ) -> Result<RealmHandle, RuntimeError> {
        let stale = match self.frames.get(frame_id) {
            Some(frame) => !Object::is(&frame.window, window),
            None => true,
        };
        if stale {
            if let Some(old) = self.frames.remove(frame_id) {
                discard_parked_vm(&old.realm.shared);
            }
            let realm = build_realm(window.clone())?;
            with_active_vm(&realm.shared, (), |vm| {
                drop_wind_queue_microtask(vm);
                vm.pin_bootstrap_atoms();
            });
            self.frames.insert(
                frame_id.to_owned(),
                FrameRealm {
                    window: window.clone(),
                    realm,
                },
            );
        }
        self.frames
            .get(frame_id)
            .map(|frame| frame.realm.clone())
            .ok_or_else(RuntimeError::busy)
    }

    fn handle_for_key(&self, key: &RealmKey) -> Result<RealmHandle, RuntimeError> {
        match key {
            RealmKey::Page => Ok(self.page.clone()),
            RealmKey::Frame(id) => self
                .frames
                .get(id)
                .map(|frame| frame.realm.clone())
                .ok_or_else(RuntimeError::busy),
        }
    }
}

fn collect_handle(handle: &RealmHandle) -> usize {
    let Ok(mut realm) = handle.inner.try_borrow_mut() else {
        return 0;
    };
    let V8Realm { host, shared, .. } = &mut *realm;
    let Some(mut lease) = VmLease::take(shared) else {
        return 0;
    };
    let vm = lease.vm();
    let before = vm.heap.gc_count();
    let _ = vm.collect_garbage(host);
    usize::from(vm.heap.gc_count() > before)
}

fn collect_all(runtime: &V8Runtime) -> usize {
    let mut swept = collect_handle(&runtime.page);
    for frame in runtime.frames.values() {
        swept += collect_handle(&frame.realm);
    }
    swept
}

fn read_realm<T>(handle: &RealmHandle, fallback: T, run: impl FnOnce(&Vm) -> T) -> T {
    let Some(lease) = VmLease::take(&handle.shared) else {
        return fallback;
    };
    run(lease.vm_ref())
}

fn total_alloc_count(runtime: &V8Runtime) -> u64 {
    let mut total = read_realm(&runtime.page, 0, |vm| vm.heap.alloc_count());
    for frame in runtime.frames.values() {
        total += read_realm(&frame.realm, 0, |vm| vm.heap.alloc_count());
    }
    total
}

fn total_live_bytes(runtime: &V8Runtime) -> usize {
    let mut total = read_realm(&runtime.page, 0, |vm| vm.heap.live_bytes());
    for frame in runtime.frames.values() {
        total += read_realm(&frame.realm, 0, |vm| vm.heap.live_bytes());
    }
    total
}

fn total_threshold(runtime: &V8Runtime) -> usize {
    let mut total = read_realm(&runtime.page, 0, |vm| vm.heap.gc_threshold());
    for frame in runtime.frames.values() {
        total += read_realm(&frame.realm, 0, |vm| vm.heap.gc_threshold());
    }
    total
}

thread_local! {
    static RUNTIME: RefCell<Option<V8Runtime>> = const { RefCell::new(None) };
    static REJECTION_HOOK: RefCell<Option<JsValue>> = const { RefCell::new(None) };
    static PENDING_STORE: RefCell<Option<(usize, Option<crate::js::wind_runtime::CodeStoreCallbacks>)>> =
        const { RefCell::new(None) };
    static RECLAIM_TICKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn eval_reclaim_threshold() -> usize {
    let next = RECLAIM_TICKS.with(|cell| {
        let n = cell.get().wrapping_add(1);
        cell.set(n);
        n
    });
    if next.is_multiple_of(4) {
        0
    } else {
        1
    }
}

fn with_runtime<T>(
    run: impl FnOnce(&mut V8Runtime) -> Result<T, RuntimeError>,
) -> Result<T, RuntimeError> {
    RUNTIME.with(|cell| {
        let mut slot = cell.try_borrow_mut().map_err(|_| RuntimeError::busy())?;
        if slot.is_none() {
            let mut runtime = V8Runtime::new()?;
            PENDING_STORE.with(|pending| {
                if let Some((min_bytes, callbacks)) = pending.borrow_mut().take() {
                    runtime.store.set(min_bytes, callbacks);
                }
            });
            *slot = Some(runtime);
        }
        let runtime = slot.as_mut().ok_or_else(RuntimeError::busy)?;
        run(runtime)
    })
}

fn with_booted_runtime<T>(run: impl FnOnce(&mut V8Runtime) -> T) -> Option<T> {
    RUNTIME.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        let runtime = slot.as_mut()?;
        Some(run(runtime))
    })
}

pub(crate) fn fire_rejection(
    vm: &mut Vm,
    shared: &SharedRef,
    kind: &str,
    promise: JsValue,
    reason: JsValue,
) {
    let _swap = VmSwap::enter(vm, shared.clone());
    REJECTION_HOOK.with(|cell| {
        let Some(hook) = cell.borrow().clone() else {
            return;
        };
        let Some(function) = hook.dyn_ref::<Function>() else {
            return;
        };
        let _ = function.call3(
            &JsValue::UNDEFINED,
            &JsValue::from_str(kind),
            &promise,
            &reason,
        );
    });
}

pub(crate) fn set_promise_rejection_hook(hook: Option<JsValue>) {
    REJECTION_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

pub(crate) fn eval_page(src: &str, url: Option<&str>) -> Result<JsValue, RuntimeError> {
    let handle = with_runtime(|runtime| Ok(runtime.page.clone()))?;
    with_realm(&handle, |vm, host, shared, code| {
        let value = eval_source_in(vm, host, code, src, false).map_err(|error| match url {
            Some(url) => RuntimeError::from_js(&error, Some((src, url)), Some(shared)),
            None => RuntimeError::from_js(&error, None, Some(shared)),
        })?;
        let out = convert_out(vm, shared, value);
        let _ = vm.reclaim_atoms(eval_reclaim_threshold());
        Ok(out)
    })
}

pub(crate) fn evaluate_module(
    entry_url: &str,
    loader: &mut dyn wind::module::runtime::ModuleSourceLoader,
) -> Result<JsValue, String> {
    let handle = with_runtime(|runtime| Ok(runtime.page.clone())).map_err(|error| error.stack)?;
    with_realm(&handle, |vm, host, shared, _code| {
        let intrinsics = vm.intrinsics;
        let mut module_runtime = wind::module::runtime::ModuleRuntime::new();
        let namespace = module_runtime
            .load_and_evaluate_vm_with_host(vm, intrinsics, loader, host, entry_url)
            .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
        let keys = wind::vm::own_enumerable_keys(vm, host, namespace)
            .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
        let object = Object::new();
        for key in keys {
            let value = wind::vm::get_element(vm, host, namespace, key)
                .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
            let key_js = convert_out(vm, shared, key);
            let value_js = convert_out(vm, shared, value);
            let _ = Reflect::set(&object, &key_js, &value_js);
        }
        drop(module_runtime);
        let _ = vm.reclaim_atoms(64);
        Ok(object.into())
    })
    .map_err(|error| error.stack)
}

pub(crate) fn eval_sync(src: &str) -> String {
    match wind::eval_fresh(src) {
        Ok(text) => text,
        Err(error) => format!("wind error: {error}"),
    }
}

pub(crate) fn run_page_jobs() -> Result<usize, RuntimeError> {
    let Some(handles) = with_booted_runtime(|runtime| {
        let mut handles = vec![runtime.page.clone()];
        handles.extend(runtime.frames.values().map(|frame| frame.realm.clone()));
        handles
    }) else {
        return Ok(0);
    };
    let mut steps = 0;
    for handle in handles {
        let drained = with_realm(&handle, |vm, host, shared, _code| {
            drain_in(vm, host).map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))
        });
        steps += drained?;
    }
    Ok(steps)
}

pub(crate) fn release_frame_realm(frame_id: &str) -> bool {
    with_booted_runtime(|runtime| {
        let Some(frame) = runtime.frames.remove(frame_id) else {
            return false;
        };
        discard_parked_vm(&frame.realm.shared);
        true
    })
    .unwrap_or(false)
}

struct EvalRequest {
    src: String,
    frame: Option<(String, JsValue)>,
    await_promise: bool,
    by_value: bool,
}

struct CallRequest {
    fn_src: String,
    this_v8: JsValue,
    args_v8: Array,
    frame: Option<(String, JsValue)>,
    await_promise: bool,
    by_value: bool,
}

enum Prepared {
    Ready(JsValue),
    WaitWind {
        key: RealmKey,
        value: Value,
        by_value: bool,
    },
    WaitV8 {
        key: RealmKey,
        promise: JsValue,
        by_value: bool,
    },
}

enum WaitKind {
    Wind,
    V8(JsValue),
}

fn host_promise(vm: &Vm, shared: &SharedRef, id: wind::value::ObjectId) -> Option<JsValue> {
    let raw = vm.heap.header(id).host_handle().raw();
    let stored = shared.borrow().lookup(raw)?;
    stored.is_instance_of::<Promise>().then_some(stored)
}

fn wait_kind(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    shared: &SharedRef,
    value: Value,
) -> Option<WaitKind> {
    let id = value.as_object()?;
    if vm.heap.kind_of(id) == wind::heap::ObjectKind::Host {
        if let Some(promise) = host_promise(vm, shared, id) {
            return Some(WaitKind::V8(promise));
        }
    }
    if vm.heap.kind_of(id) == wind::heap::ObjectKind::Promise {
        return Some(WaitKind::Wind);
    }
    let then_atom = vm.atoms.intern("then");
    let then_val = wind::vm::get_property(vm, host, value, then_atom).ok()?;
    wind::vm::is_callable(vm, then_val).then_some(WaitKind::Wind)
}

fn prepare_result(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    shared: &SharedRef,
    key: RealmKey,
    value: Value,
    await_promise: bool,
    by_value: bool,
) -> Result<Prepared, RuntimeError> {
    if await_promise {
        if let Some(kind) = wait_kind(vm, host, shared, value) {
            return Ok(match kind {
                WaitKind::Wind => Prepared::WaitWind {
                    key,
                    value,
                    by_value,
                },
                WaitKind::V8(promise) => Prepared::WaitV8 {
                    key,
                    promise,
                    by_value,
                },
            });
        }
    }
    let marshaled = marshal_in(vm, shared, value, by_value)?;
    Ok(Prepared::Ready(marshaled))
}

fn handle_and_key(
    frame: &Option<(String, JsValue)>,
) -> Result<(RealmHandle, RealmKey), RuntimeError> {
    match frame {
        Some((frame_id, window)) => {
            let handle = with_runtime(|runtime| runtime.ensure_frame_handle(frame_id, window))?;
            Ok((handle, RealmKey::Frame(frame_id.clone())))
        }
        None => {
            let handle = with_runtime(|runtime| Ok(runtime.page.clone()))?;
            Ok((handle, RealmKey::Page))
        }
    }
}

fn prepare_eval(request: &EvalRequest) -> Result<Prepared, RuntimeError> {
    let (handle, key) = handle_and_key(&request.frame)?;
    with_realm(&handle, |vm, host, shared, code| {
        let value = eval_source_in(vm, host, code, &request.src, false)
            .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
        let prepared = prepare_result(
            vm,
            host,
            shared,
            key,
            value,
            request.await_promise,
            request.by_value,
        )?;
        let _ = vm.reclaim_atoms(eval_reclaim_threshold());
        Ok(prepared)
    })
}

fn prepare_call(request: &CallRequest) -> Result<Prepared, RuntimeError> {
    let (handle, key) = handle_and_key(&request.frame)?;
    with_realm(&handle, |vm, host, shared, code| {
        let fn_src = format!("({})", request.fn_src);
        let callee = eval_source_in(vm, host, code, &fn_src, false)
            .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
        if !wind::vm::is_callable(vm, callee) {
            return Err(RuntimeError {
                kind: ErrorKind::TypeError,
                stack: "TypeError: callFunctionOn target is not a function".to_owned(),
                message: "callFunctionOn target is not a function".to_owned(),
                v8_error: None,
            });
        }
        let use_global = request.frame.is_some() && request.this_v8.is_undefined();
        let this_wind = if use_global {
            vm.global_object
                .map_or(Value::UNDEFINED, Value::from_object)
        } else {
            convert_in(vm, shared, &request.this_v8)
        };
        let mut args = Vec::with_capacity(request.args_v8.length() as usize);
        for index in 0..request.args_v8.length() {
            args.push(convert_in(vm, shared, &request.args_v8.get(index)));
        }
        let value = vm
            .call_value(callee, this_wind, &args, host)
            .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
        drain_in(vm, host).map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
        let prepared = prepare_result(
            vm,
            host,
            shared,
            key,
            value,
            request.await_promise,
            request.by_value,
        )?;
        let _ = vm.reclaim_atoms(eval_reclaim_threshold());
        Ok(prepared)
    })
}

struct WindWait {
    key: RealmKey,
    promise: Promise,
}

fn start_wind_wait(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    shared: &SharedRef,
    key: RealmKey,
    value: Value,
) -> Result<WindWait, RuntimeError> {
    let resolvers = Promise::with_resolvers::<JsValue, JsValue>();
    let promise: Promise = resolvers.promise();
    let resolve_js: JsValue = resolvers.resolve().into();
    let reject_js: JsValue = resolvers.reject().into();
    let resolve_w = convert_in(vm, shared, &resolve_js);
    let reject_w = convert_in(vm, shared, &reject_js);
    let then_atom = vm.atoms.intern("then");
    let then_w = wind::vm::get_property(vm, host, value, then_atom)
        .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
    vm.native_objects.push(value);
    vm.call_value(then_w, value, &[resolve_w, reject_w], host)
        .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
    let _ = drain_in(vm, host);
    Ok(WindWait { key, promise })
}

async fn drive_prepared(prepared: Prepared) -> Result<JsValue, RuntimeError> {
    match prepared {
        Prepared::Ready(value) => Ok(value),
        Prepared::WaitV8 {
            key,
            promise,
            by_value,
        } => {
            let outcome = wasm_bindgen_futures::JsFuture::from(Promise::resolve(&promise)).await;
            let value = match outcome {
                Ok(value) => value,
                Err(error) => {
                    let handle = with_runtime(|runtime| runtime.handle_for_key(&key))?;
                    return Err(RuntimeError::from_v8(&handle.shared, &error));
                }
            };
            if !by_value {
                return Ok(value);
            }
            let handle = with_runtime(|runtime| runtime.handle_for_key(&key))?;
            with_realm(&handle, |vm, _host, shared, _code| {
                let wind_value = convert_in(vm, shared, &value);
                marshal_in(vm, shared, wind_value, true)
            })
        }
        Prepared::WaitWind {
            key,
            value,
            by_value,
        } => {
            let handle = with_runtime(|runtime| runtime.handle_for_key(&key))?;
            let wait = with_realm(&handle, |vm, host, shared, _code| {
                start_wind_wait(vm, host, shared, key, value)
            })?;
            let outcome = wasm_bindgen_futures::JsFuture::from(wait.promise).await;
            let value = match outcome {
                Ok(value) => value,
                Err(error) => {
                    let handle = with_runtime(|runtime| runtime.handle_for_key(&wait.key))?;
                    return Err(RuntimeError::from_v8(&handle.shared, &error));
                }
            };
            if !by_value {
                return Ok(value);
            }
            let handle = with_runtime(|runtime| runtime.handle_for_key(&wait.key))?;
            with_realm(&handle, |vm, _host, shared, _code| {
                let wind_value = convert_in(vm, shared, &value);
                marshal_in(vm, shared, wind_value, true)
            })
        }
    }
}

fn spawn_cdp(
    future: impl std::future::Future<Output = Result<JsValue, RuntimeError>> + 'static,
) -> Promise {
    wasm_bindgen_futures::future_to_promise(AssertUnwindSafe(async move {
        future.await.map_err(|error| error_to_js(&error))
    }))
}

pub(crate) fn spawn_eval_cdp(
    src: String,
    frame: Option<(String, JsValue)>,
    await_promise: bool,
    by_value: bool,
) -> Promise {
    spawn_cdp(async move {
        let request = EvalRequest {
            src,
            frame,
            await_promise,
            by_value,
        };
        let prepared = prepare_eval(&request)?;
        drive_prepared(prepared).await
    })
}

pub(crate) fn spawn_call_cdp(
    fn_src: String,
    this_v8: JsValue,
    args_v8: Array,
    frame: Option<(String, JsValue)>,
    await_promise: bool,
    by_value: bool,
) -> Promise {
    spawn_cdp(async move {
        let request = CallRequest {
            fn_src,
            this_v8,
            args_v8,
            frame,
            await_promise,
            by_value,
        };
        let prepared = prepare_call(&request)?;
        drive_prepared(prepared).await
    })
}

pub(crate) fn cycle_collect(idle_skip: bool) -> f64 {
    with_booted_runtime(|runtime| {
        if idle_skip {
            let live = total_live_bytes(runtime);
            let threshold = total_threshold(runtime);
            if live < threshold || runtime.cycle.last_alloc == Some(total_alloc_count(runtime)) {
                runtime.cycle.skipped += 1;
                return 0.0;
            }
        }
        let started = js_sys::Date::now();
        let swept = collect_all(runtime) as u64;
        runtime.cycle.runs += 1;
        runtime.cycle.dead += swept;
        runtime.cycle.last_alloc = Some(total_alloc_count(runtime));
        let elapsed = (js_sys::Date::now() - started).max(0.0);
        runtime.cycle.last_ms = elapsed;
        elapsed
    })
    .unwrap_or(0.0)
}

pub(crate) fn cycle_stats() -> String {
    with_booted_runtime(|runtime| {
        let cycle = &runtime.cycle;
        format!(
            "{{\"ccRuns\":{},\"ccGrayPins\":0,\"ccWeakV8\":0,\"ccDeadV8\":{},\"ccWeakened\":0,\"ccRevoked\":0,\"ccDeadReads\":0,\"ccLastMs\":{},\"ccSkipped\":{},\"ccCarried\":0}}",
            cycle.runs, cycle.dead, cycle.last_ms, cycle.skipped
        )
    })
    .unwrap_or_else(|| {
        "{\"ccRuns\":0,\"ccGrayPins\":0,\"ccWeakV8\":0,\"ccDeadV8\":0,\"ccWeakened\":0,\"ccRevoked\":0,\"ccDeadReads\":0,\"ccLastMs\":0,\"ccSkipped\":0,\"ccCarried\":0}".to_owned()
    })
}

pub(crate) fn force_collect() -> String {
    with_runtime(|runtime| {
        let before = total_live_bytes(runtime);
        let _ = collect_all(runtime);
        let after = total_live_bytes(runtime);
        let threshold = total_threshold(runtime);
        Ok(format!(
            "{{\"beforeBytes\":{before},\"afterBytes\":{after},\"threshold\":{threshold}}}"
        ))
    })
    .unwrap_or_else(|error| {
        crate::js::wind_wasm_exports::error_report_json(&crate::js::wind_runtime::RuntimeError {
            kind: error.kind,
            stack: error.stack,
        })
    })
}

struct StoreBridge {
    min_bytes: Cell<usize>,
    callbacks: RefCell<Option<crate::js::wind_runtime::CodeStoreCallbacks>>,
    reads: Cell<u64>,
    failures: Cell<u64>,
    flushes: Cell<u64>,
}

impl Default for StoreBridge {
    fn default() -> Self {
        Self {
            min_bytes: Cell::new(0),
            callbacks: RefCell::new(None),
            reads: Cell::new(0),
            failures: Cell::new(0),
            flushes: Cell::new(0),
        }
    }
}

impl StoreBridge {
    fn set(
        &mut self,
        min_bytes: usize,
        callbacks: Option<crate::js::wind_runtime::CodeStoreCallbacks>,
    ) {
        self.min_bytes.set(min_bytes);
        *self.callbacks.get_mut() = callbacks;
        self.reads.set(0);
        self.failures.set(0);
        self.flushes.set(0);
    }
}

impl SwapStore for StoreBridge {
    fn min_bytes(&self) -> usize {
        self.min_bytes.get()
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut slot = self.callbacks.borrow_mut();
        (slot.as_mut()?.put)(bytes)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let mut slot = self.callbacks.borrow_mut();
        let Some(callbacks) = slot.as_mut() else {
            return false;
        };
        self.reads.set(self.reads.get() + 1);
        out.clear();
        let ok = (callbacks.read)(key, offset, len, out) && out.len() == len;
        if !ok {
            self.failures.set(self.failures.get() + 1);
        }
        ok
    }

    fn release(&self, key: u32, len: usize) {
        let mut slot = self.callbacks.borrow_mut();
        if let Some(callbacks) = slot.as_mut() {
            (callbacks.release)(key, len);
        }
    }

    fn flush(&self) {
        let mut slot = self.callbacks.borrow_mut();
        if let Some(callbacks) = slot.as_mut() {
            self.flushes.set(self.flushes.get() + 1);
            (callbacks.flush)();
        }
    }
}

fn js_code_store_callbacks(
    put: Function,
    read: Function,
    release: Function,
    flush: Function,
) -> crate::js::wind_runtime::CodeStoreCallbacks {
    crate::js::wind_runtime::CodeStoreCallbacks {
        put: Box::new(move |bytes: &[u8]| {
            let view = js_sys::Uint8Array::from(bytes);
            let key = put.call1(&JsValue::UNDEFINED, &view).ok()?.as_f64()?;
            if !key.is_finite() || key < 0.0 || key > f64::from(u32::MAX) {
                return None;
            }
            Some(key as u32)
        }),
        read: Box::new(
            move |key: u32, offset: usize, len: usize, out: &mut Vec<u8>| {
                let Ok(value) = read.call3(
                    &JsValue::UNDEFINED,
                    &JsValue::from_f64(f64::from(key)),
                    &JsValue::from_f64(offset as f64),
                    &JsValue::from_f64(len as f64),
                ) else {
                    return false;
                };
                let Ok(bytes) = value.dyn_into::<js_sys::Uint8Array>() else {
                    return false;
                };
                out.extend_from_slice(&bytes.to_vec());
                true
            },
        ),
        release: Box::new(move |key: u32, len: usize| {
            let _ = release.call2(
                &JsValue::UNDEFINED,
                &JsValue::from_f64(f64::from(key)),
                &JsValue::from_f64(len as f64),
            );
        }),
        flush: Box::new(move || {
            let _ = flush.call0(&JsValue::UNDEFINED);
        }),
    }
}

fn pressure_round() -> usize {
    RUNTIME.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return 0;
        };
        let Some(runtime) = borrow.as_mut() else {
            return 0;
        };
        let store = &runtime.store;
        let shared = runtime.page.shared.clone();
        let Some(mut lease) = VmLease::take(&shared) else {
            return 0;
        };
        let vm = lease.vm();
        let chunk_count = vm.chunks.len();
        for index in 1..=chunk_count {
            let Some(raw) = NonZeroU32::new(index as u32) else {
                break;
            };
            let _ = evict_chunk(&mut vm.chunks, ChunkId::new(raw), store);
        }
        SwapStore::flush(store);
        0
    })
}

pub(crate) fn set_code_store(
    min_bytes: usize,
    put: Option<Function>,
    read: Option<Function>,
    release: Option<Function>,
    flush: Option<Function>,
) {
    let callbacks = match (put, read, release, flush) {
        (Some(put), Some(read), Some(release), Some(flush)) => {
            Some(js_code_store_callbacks(put, read, release, flush))
        }
        _ => None,
    };
    let mut pending = Some(callbacks);
    if with_booted_runtime(|runtime| runtime.store.set(min_bytes, pending.take().flatten()))
        .is_none()
    {
        PENDING_STORE.with(|slot| *slot.borrow_mut() = Some((min_bytes, pending.take().flatten())));
    }
    crate::swap_alloc::set_hook(Some(pressure_round));
}

pub(crate) struct BridgeStats {
    pub booted: bool,
    pub heap_bytes: usize,
    pub gc_threshold: usize,
    pub depth: u32,
    pub max: u32,
    pub unchap: u32,
    pub interner_len: usize,
    pub interner_reclaims: u64,
    pub pending_mods: usize,
    pub v8_pins: u64,
    pub boa_pins: u64,
    pub released_v8: u64,
    pub released_boa: u64,
}

pub(crate) fn is_bridged(value: &JsValue) -> bool {
    RUNTIME.with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return false;
        };
        let Some(runtime) = borrow.as_ref() else {
            return false;
        };
        if runtime
            .page
            .shared
            .borrow()
            .proxy_wind_value(value)
            .is_some()
        {
            return true;
        }
        runtime.frames.values().any(|frame| {
            frame
                .realm
                .shared
                .borrow()
                .proxy_wind_value(value)
                .is_some()
        })
    })
}

pub(crate) fn bridge_ever_minted() -> bool {
    super::handles::bridge_ever_minted()
}

pub(crate) fn bridge_stats() -> BridgeStats {
    let (depth, max, unchap) = super::handles::reentry_stats();
    let (
        booted,
        heap_bytes,
        gc_threshold,
        interner_len,
        interner_reclaims,
        v8_pins,
        boa_pins,
        released_v8,
        released_boa,
    ) = RUNTIME.with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return (true, 0, 0, 0, 0, 0, 0, 0, 0);
        };
        let Some(runtime) = borrow.as_ref() else {
            return (false, 0, 0, 0, 0, 0, 0, 0, 0);
        };
        let heap = total_live_bytes(runtime);
        let (threshold, interner_len, interner_reclaims) =
            read_realm(&runtime.page, (0, 0, 0), |vm| {
                (
                    vm.heap.gc_threshold(),
                    vm.atoms.live_len(),
                    vm.atoms.reclaims(),
                )
            });
        let mut pins = [0u64; 4];
        for shared in std::iter::once(&runtime.page.shared)
            .chain(runtime.frames.values().map(|frame| &frame.realm.shared))
        {
            let (v8_pins, boa_pins, released_v8, released_boa) = shared.borrow().pin_counts();
            pins[0] += v8_pins;
            pins[1] += boa_pins;
            pins[2] += released_v8;
            pins[3] += released_boa;
        }
        (
            true,
            heap,
            threshold,
            interner_len,
            interner_reclaims,
            pins[0],
            pins[1],
            pins[2],
            pins[3],
        )
    });
    BridgeStats {
        booted,
        heap_bytes,
        gc_threshold,
        depth,
        max,
        unchap,
        interner_len,
        interner_reclaims,
        pending_mods: 0,
        v8_pins,
        boa_pins,
        released_v8,
        released_boa,
    }
}

pub(crate) fn code_stats() -> String {
    RUNTIME.with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return empty_code_stats();
        };
        let Some(runtime) = borrow.as_ref() else {
            return empty_code_stats();
        };
        let store = &runtime.store;
        let reads = store.reads.get();
        let failures = store.failures.get();
        let flushes = store.flushes.get();
        let (
            blocks,
            blocks_run,
            source_bytes,
            packed_bytes,
            expanded_bytes,
            ic_bytes,
            source_map_bytes,
            other_bytes,
        ) = read_realm(&runtime.page, (0, 0, 0, 0, 0, 0, 0, 0), |vm| {
            vm.chunks.code_stats()
        });
        format!(
            "{{\"blocks\":{blocks},\"blocksRun\":{blocks_run},\"sourceTexts\":{blocks},\"sourceBytes\":{source_bytes},\"sourceSwappedTexts\":0,\"sourceSwappedBytes\":0,\"sourceReads\":0,\"storeFailures\":{failures},\"swappedBlocks\":0,\"swappedBytes\":0,\"bytecodeReads\":{reads},\"flushes\":{flushes},\"flushableBlocks\":0,\"forcedRounds\":0,\"packedBytes\":{packed_bytes},\"expandedBytes\":{expanded_bytes},\"icBytes\":{ic_bytes},\"sourceMapBytes\":{source_map_bytes},\"otherBytes\":{other_bytes},\"bodiesSwapped\":0,\"bodyFaults\":{failures},\"bodyRecords\":0,\"bodyRecordBytes\":0,\"bodySkips\":0}}"
        )
    })
}

fn empty_code_stats() -> String {
    "{\"blocks\":0,\"blocksRun\":0,\"sourceTexts\":0,\"sourceBytes\":0,\"sourceSwappedTexts\":0,\"sourceSwappedBytes\":0,\"sourceReads\":0,\"storeFailures\":0,\"swappedBlocks\":0,\"swappedBytes\":0,\"bytecodeReads\":0,\"flushes\":0,\"flushableBlocks\":0,\"forcedRounds\":0,\"packedBytes\":0,\"expandedBytes\":0,\"icBytes\":0,\"sourceMapBytes\":0,\"otherBytes\":0,\"bodiesSwapped\":0,\"bodyFaults\":0,\"bodyRecords\":0,\"bodyRecordBytes\":0,\"bodySkips\":0}".to_owned()
}
