// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The wasm32 Wind runtime: page and frame realms bound to the V8 host, CDP eval/call with
//! promise awaiting, rejections, code store, and GC stats.

use std::cell::RefCell;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;
use std::sync::Arc;

use js_sys::{Array, Function, Object, Promise};
use wasm_bindgen::{JsCast, JsValue};
use wind::compiler::bytecode::CodeStats;
use wind::error::ErrorKind;
use wind::host::CodeStore as SwapStore;
use wind::value::{ChunkId, Value};
use wind::vm::Vm;

use super::backend::V8Host;
use super::convert::check_crossing;
use super::handles::{SharedRef, VmLease, VmSwap, discard_parked_vm};
use super::modules::reclaim_idle_atoms;
use super::realm::{
    RealmHandle, V8Realm, build_realm, convert_in, convert_out, drain_in, eval_source_in_owned,
    marshal_in, with_realm,
};
use super::roots::{HostRoot, VmRootScope};
use super::store::{IsolateStore, StoreBridge, bridge, js_code_store_callbacks};
use crate::js::wind_bridge::WindBridgeHost;
use crate::js::wind_eval::eval_owned_script;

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

pub(crate) struct V8Runtime {
    page: RealmHandle,
    frames: HashMap<String, FrameRealm>,
    store: Rc<StoreBridge>,
}

fn attach_store(handle: &RealmHandle) {
    if let Some(mut lease) = VmLease::take(&handle.shared) {
        lease.vm().set_code_store(Arc::new(IsolateStore));
    }
}

impl V8Runtime {
    fn new() -> Result<Self, RuntimeError> {
        super::modules::reset_module_state();
        let store = bridge();
        store.set(0, None);
        let page = build_realm(None)?;
        attach_store(&page);
        Ok(Self {
            page,
            frames: HashMap::new(),
            store,
        })
    }

    fn realm_handles(&self) -> Vec<RealmHandle> {
        let mut handles = Vec::with_capacity(1 + self.frames.len());
        handles.push(self.page.clone());
        handles.extend(self.frames.values().map(|frame| frame.realm.clone()));
        handles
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
                if let Ok(mut state) = old.realm.shared.try_borrow_mut() {
                    state.state = crate::js::wind_bridge::security::RealmState::Disposed;
                }
                let realm = super::dom::realm_id(&old.realm.shared);
                discard_parked_vm(&old.realm.shared);
                crate::js::wind_dom_fastpath::evict_realm(realm);
            }
            let realm = build_realm(Some(window.clone()))?;
            attach_store(&realm);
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
            let runtime = V8Runtime::new()?;
            PENDING_STORE.with(|pending| {
                if let Some((min_bytes, callbacks)) = pending.borrow_mut().take() {
                    runtime.store.set(min_bytes, callbacks);
                }
            });
            for handle in runtime.realm_handles() {
                attach_store(&handle);
            }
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

pub(super) fn cycle_handles() -> Option<Vec<RealmHandle>> {
    with_booted_runtime(|runtime| runtime.realm_handles())
}

pub(crate) fn fire_rejection(
    vm: &mut Vm,
    shared: &SharedRef,
    kind: &str,
    promise: JsValue,
    reason: JsValue,
) {
    let Some(_swap) = VmSwap::enter(vm, shared.clone()) else {
        return;
    };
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

pub(crate) fn fire_exception(vm: &mut Vm, shared: &SharedRef, error: JsValue) {
    let Some(function) = crate::js::internals::report_exception_hook() else {
        return;
    };
    let Some(_swap) = VmSwap::enter(vm, shared.clone()) else {
        return;
    };
    let _ = function.call1(&JsValue::UNDEFINED, &error);
}

pub(crate) fn eval_page(src: String, url: Option<&str>) -> Result<JsValue, RuntimeError> {
    let handle = with_runtime(|runtime| Ok(runtime.page.clone()))?;
    with_realm(&handle, |vm, host, shared| {
        let outcome = eval_owned_script(
            vm,
            host,
            src,
            url,
            |vm, host, value| drain_in(vm, host, value).map(|_| ()),
            |error, source| (error.clone(), source.map(str::to_owned)),
        );
        let value = match outcome {
            Ok(value) => value,
            Err((error, source)) => {
                let located = source.as_deref().map(|text| (text, url.unwrap_or("")));
                return Err(super::construct_result::wind_error_to_runtime(
                    vm, host, shared, &error, located,
                ));
            }
        };
        let out = convert_out(vm, shared, value);
        check_crossing(vm).map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
        let _ = reclaim_idle_atoms(vm, eval_reclaim_threshold());
        Ok(out)
    })
}

pub(super) fn with_page_realm<T>(
    run: impl FnOnce(&mut Vm, &mut WindBridgeHost<V8Host>, &SharedRef) -> Result<T, RuntimeError>,
) -> Result<T, RuntimeError> {
    let handle = with_runtime(|runtime| Ok(runtime.page.clone()))?;
    with_realm(&handle, |vm, host, shared| run(vm, host, shared))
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
        let drained = with_realm(&handle, |vm, host, shared| {
            drain_in(vm, host, Value::UNDEFINED).map_err(|error| {
                super::construct_result::wind_error_to_runtime(vm, host, shared, &error, None)
            })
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
        if let Ok(mut state) = frame.realm.shared.try_borrow_mut() {
            state.state = crate::js::wind_bridge::security::RealmState::Disposed;
        }
        let realm = super::dom::realm_id(&frame.realm.shared);
        discard_parked_vm(&frame.realm.shared);
        crate::js::wind_dom_fastpath::evict_realm(realm);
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
        root: HostRoot,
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
    if !vm.heap.is_live(id) {
        return None;
    }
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
    if !vm.heap.is_live(id) {
        return None;
    }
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
    let mut scope = VmRootScope::enter(vm);
    scope.root(value);
    if await_promise {
        if let Some(kind) = wait_kind(scope.vm(), host, shared, value) {
            return Ok(match kind {
                WaitKind::Wind => Prepared::WaitWind {
                    key,
                    root: HostRoot::new(scope.vm(), shared, value),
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
    let marshaled = marshal_in(scope.vm(), shared, value, by_value)?;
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

fn prepare_eval(request: EvalRequest) -> Result<Prepared, RuntimeError> {
    let EvalRequest {
        src,
        frame,
        await_promise,
        by_value,
    } = request;
    let (handle, key) = handle_and_key(&frame)?;
    with_realm(&handle, |vm, host, shared| {
        let value = eval_source_in_owned(vm, host, src, None).map_err(|error| {
            super::construct_result::wind_error_to_runtime(vm, host, shared, &error, None)
        })?;
        let prepared = prepare_result(vm, host, shared, key, value, await_promise, by_value)?;
        let _ = reclaim_idle_atoms(vm, eval_reclaim_threshold());
        Ok(prepared)
    })
}

fn prepare_call(request: CallRequest) -> Result<Prepared, RuntimeError> {
    let CallRequest {
        fn_src,
        this_v8,
        args_v8,
        frame,
        await_promise,
        by_value,
    } = request;
    let (handle, key) = handle_and_key(&frame)?;
    with_realm(&handle, |vm, host, shared| {
        let mut scope = VmRootScope::enter(vm);
        let wrapped = format!("({fn_src})");
        drop(fn_src);
        let callee = eval_source_in_owned(scope.vm(), host, wrapped, None)
            .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
        scope.root(callee);
        if !wind::vm::is_callable(scope.vm(), callee) {
            return Err(RuntimeError {
                kind: ErrorKind::TypeError,
                stack: "TypeError: callFunctionOn target is not a function".to_owned(),
                message: "callFunctionOn target is not a function".to_owned(),
                v8_error: None,
            });
        }
        let use_global = frame.is_some() && this_v8.is_undefined();
        let this_wind = if use_global {
            scope
                .vm()
                .global_object
                .map_or(Value::UNDEFINED, Value::from_object)
        } else {
            convert_in(scope.vm(), shared, &this_v8)
        };
        scope.root(this_wind);
        let mut args = Vec::with_capacity(args_v8.length() as usize);
        for index in 0..args_v8.length() {
            let arg = convert_in(scope.vm(), shared, &args_v8.get(index));
            scope.root(arg);
            args.push(arg);
        }
        let value = scope
            .vm()
            .call_value(callee, this_wind, &args, host)
            .map_err(|error| {
                super::construct_result::wind_error_to_runtime(
                    scope.vm(),
                    host,
                    shared,
                    &error,
                    None,
                )
            })?;
        scope.root(value);
        drain_in(scope.vm(), host, value).map_err(|error| {
            super::construct_result::wind_error_to_runtime(scope.vm(), host, shared, &error, None)
        })?;
        let prepared = prepare_result(
            scope.vm(),
            host,
            shared,
            key,
            value,
            await_promise,
            by_value,
        )?;
        let _ = reclaim_idle_atoms(scope.vm(), eval_reclaim_threshold());
        Ok(prepared)
    })
}

struct WindWait {
    promise: Promise,
}

fn start_wind_wait(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    shared: &SharedRef,
    root: HostRoot,
) -> Result<WindWait, RuntimeError> {
    let mut scope = VmRootScope::enter(vm);
    let value = root.take_and_unroot(scope.vm());
    scope.root(value);
    let (promise, resolve_w, reject_w) = {
        let _guard = super::buffers::BinaryCrossing::enter(shared, true);
        let resolvers = Promise::with_resolvers::<JsValue, JsValue>();
        let promise: Promise = resolvers.promise();
        let resolve_js: JsValue = resolvers.resolve().into();
        let reject_js: JsValue = resolvers.reject().into();
        let resolve_w = convert_in(scope.vm(), shared, &resolve_js);
        scope.root(resolve_w);
        let reject_w = convert_in(scope.vm(), shared, &reject_js);
        scope.root(reject_w);
        (promise, resolve_w, reject_w)
    };
    let then_atom = scope.vm().atoms.intern("then");
    let subscribed =
        wind::vm::get_property(scope.vm(), host, value, then_atom).and_then(|then_w| {
            scope.root(then_w);
            scope
                .vm()
                .call_value(then_w, value, &[resolve_w, reject_w], host)
        });
    if subscribed.is_ok() {
        let _ = drain_in(scope.vm(), host, value);
    }
    subscribed.map_err(|error| {
        super::construct_result::wind_error_to_runtime(scope.vm(), host, shared, &error, None)
    })?;
    Ok(WindWait { promise })
}

async fn drive_prepared(prepared: Prepared) -> Result<JsValue, RuntimeError> {
    match prepared {
        Prepared::Ready(value) => Ok(value),
        Prepared::WaitV8 {
            key,
            promise,
            by_value,
        } => {
            let handle = with_runtime(|runtime| runtime.handle_for_key(&key))?;
            let outcome = {
                let _guard = super::buffers::BinaryCrossing::enter(&handle.shared, true);
                wasm_bindgen_futures::JsFuture::from(Promise::resolve(&promise)).await
            };
            let value = match outcome {
                Ok(value) => value,
                Err(error) => {
                    return Err(RuntimeError::from_v8(&handle.shared, &error));
                }
            };
            if !by_value {
                return Ok(value);
            }
            with_realm(&handle, |vm, _host, shared| {
                let wind_value = convert_in(vm, shared, &value);
                marshal_in(vm, shared, wind_value, true)
            })
        }
        Prepared::WaitWind {
            key,
            root,
            by_value,
        } => {
            let handle = with_runtime(|runtime| runtime.handle_for_key(&key))?;
            let wait = with_realm(&handle, |vm, host, shared| {
                start_wind_wait(vm, host, shared, root)
            })?;
            let outcome = {
                let _guard = super::buffers::BinaryCrossing::enter(&handle.shared, true);
                wasm_bindgen_futures::JsFuture::from(wait.promise).await
            };
            let value = match outcome {
                Ok(value) => value,
                Err(error) => {
                    return Err(RuntimeError::from_v8(&handle.shared, &error));
                }
            };
            if !by_value {
                return Ok(value);
            }
            with_realm(&handle, |vm, _host, shared| {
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
        let prepared = prepare_eval(request)?;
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
        let prepared = prepare_call(request)?;
        drive_prepared(prepared).await
    })
}

pub(crate) fn cycle_collect(idle_skip: bool) -> f64 {
    super::cc::cycle_collect(idle_skip)
}

pub(crate) fn cycle_stats() -> String {
    super::cc::cycle_stats()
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

fn pressure_round() -> usize {
    let Some((handle, store)) = RUNTIME.with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return None;
        };
        let runtime = borrow.as_ref()?;
        Some((runtime.page.clone(), Rc::clone(&runtime.store)))
    }) else {
        return 0;
    };
    if !store.installed() {
        return 0;
    }
    let Some(mut lease) = VmLease::take(&handle.shared) else {
        return 0;
    };
    let vm = lease.vm();
    let chunk_count = vm.chunks().len();
    let mut freed = 0usize;
    for index in 1..=chunk_count {
        let Some(raw) = NonZeroU32::new(index as u32) else {
            break;
        };
        let id = ChunkId::new(raw);
        let bytes = vm.chunks().get(id).map_or(0, |chunk| chunk.memory_bytes());
        if let Ok(true) = vm.evict_chunk_round(id, store.as_ref()) {
            freed = freed.saturating_add(bytes);
        }
    }
    SwapStore::flush(store.as_ref());
    freed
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
    let booted = with_booted_runtime(|runtime| {
        runtime.store.set(min_bytes, pending.take().flatten());
        runtime.realm_handles()
    });
    if let Some(handles) = booted {
        for handle in &handles {
            attach_store(handle);
        }
    } else {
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
    let (depth, max, unchap) = crate::js::reentry_stats::stats();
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
        let CodeStats {
            blocks,
            blocks_run,
            source_texts,
            source_bytes,
            packed_bytes,
            expanded_bytes,
            ic_bytes,
            source_map_bytes,
            other_bytes,
        } = read_realm(&runtime.page, CodeStats::default(), Vm::code_stats);
        format!(
            "{{\"blocks\":{blocks},\"blocksRun\":{blocks_run},\"sourceTexts\":{source_texts},\"sourceBytes\":{source_bytes},\"sourceSwappedTexts\":0,\"sourceSwappedBytes\":0,\"sourceReads\":0,\"storeFailures\":{failures},\"swappedBlocks\":0,\"swappedBytes\":0,\"bytecodeReads\":{reads},\"flushes\":{flushes},\"flushableBlocks\":0,\"forcedRounds\":0,\"packedBytes\":{packed_bytes},\"expandedBytes\":{expanded_bytes},\"icBytes\":{ic_bytes},\"sourceMapBytes\":{source_map_bytes},\"otherBytes\":{other_bytes},\"bodiesSwapped\":0,\"bodyFaults\":{failures},\"bodyRecords\":0,\"bodyRecordBytes\":0,\"bodySkips\":0}}"
        )
    })
}

fn empty_code_stats() -> String {
    "{\"blocks\":0,\"blocksRun\":0,\"sourceTexts\":0,\"sourceBytes\":0,\"sourceSwappedTexts\":0,\"sourceSwappedBytes\":0,\"sourceReads\":0,\"storeFailures\":0,\"swappedBlocks\":0,\"swappedBytes\":0,\"bytecodeReads\":0,\"flushes\":0,\"flushableBlocks\":0,\"forcedRounds\":0,\"packedBytes\":0,\"expandedBytes\":0,\"icBytes\":0,\"sourceMapBytes\":0,\"otherBytes\":0,\"bodiesSwapped\":0,\"bodyFaults\":0,\"bodyRecords\":0,\"bodyRecordBytes\":0,\"bodySkips\":0}".to_owned()
}
