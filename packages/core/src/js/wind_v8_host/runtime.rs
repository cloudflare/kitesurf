// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The wasm32 Wind runtime: page and frame realms bound to the V8 host, CDP eval/call with
//! promise awaiting, rejections, code store, and GC stats.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;

use js_sys::{Array, Function, Object, Promise, Reflect};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wind::builtins::json_codec::json_stringify_value;
use wind::builtins::promise::drain_microtasks;
use wind::code_store::{CodeStore, load_bundle_into_vm};
use wind::compiler::evict_chunk;
use wind::error::{ErrorKind, JsError};
use wind::host::{CodeStore as SwapStore, HostHandle};
use wind::realm::{Realm, RealmSnapshot};
use wind::value::{ChunkId, Value};
use wind::vm::Vm;

use super::backend::{V8Host, v8_error_to_wind};
use super::convert::{v8_to_wind, wind_to_v8};
use super::handles::{SharedRef, park_vm, return_active_vm, take_active_vm};
use crate::js::wind_bridge::WindBridgeHost;
use crate::js::wind_eval::FormattedError;
use crate::js::wind_wasm_exports::{by_value_envelope, error_name};

const MICROTASK_STEPS: usize = 4096;

#[derive(Clone, Debug)]
pub(crate) struct RuntimeError {
    pub kind: ErrorKind,
    pub stack: String,
}

impl RuntimeError {
    fn from_js(error: &JsError, source: Option<(&str, &str)>) -> Self {
        let stack = match source {
            Some((source, url)) => FormattedError::at_source(error, source, url).stack,
            None => FormattedError::from_js_error(error).stack,
        };
        Self {
            kind: error.kind,
            stack,
        }
    }

    fn from_v8(value: &JsValue) -> Self {
        let error = v8_error_to_wind(value);
        Self::from_js(&error, None)
    }

    fn busy() -> Self {
        Self {
            kind: ErrorKind::InternalError,
            stack: "InternalError: wind runtime re-entered".to_owned(),
        }
    }
}

pub(crate) fn error_to_js(error: &RuntimeError) -> JsValue {
    let name = error_name(error.kind);
    let value: JsValue = js_sys::Error::new(&error.stack).into();
    let _ = Reflect::set(&value, &JsValue::from_str("name"), &JsValue::from_str(name));
    value
}

enum RealmKey {
    Page,
    Frame(String),
}

struct V8Realm {
    realm: Realm,
    host: WindBridgeHost<V8Host>,
    shared: SharedRef,
    code: CodeStore,
}

impl V8Realm {
    fn build(target: JsValue) -> Result<Self, RuntimeError> {
        let snapshot = RealmSnapshot::shared().map_err(|e| RuntimeError::from_js(&e, None))?;
        let mut realm = snapshot.instantiate();
        let backend = V8Host::new(target);
        let shared = backend.shared().clone();
        let host = WindBridgeHost::new(backend);
        let handle = shared.borrow().global_handle;
        let global = realm.vm.alloc_host_object(HostHandle::new(handle), false);
        if let Some(id) = global.as_object() {
            realm.vm.global_object = Some(id);
            let atom = realm.vm.atoms.intern("globalThis");
            realm.vm.declare_global(atom, global, true);
        }
        Ok(Self {
            realm,
            host,
            shared,
            code: CodeStore::default(),
        })
    }

    fn eval_source(&mut self, source: &str, is_module: bool) -> Result<Value, JsError> {
        let bundle = self.code.get_or_compile(source, is_module)?;
        let chunk = load_bundle_into_vm(&bundle, &mut self.realm.vm)?;
        let this = self
            .realm
            .vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object);
        let value = self
            .realm
            .vm
            .execute_chunk(chunk, this, &[], &mut self.host)?;
        self.drain()?;
        Ok(value)
    }

    fn drain(&mut self) -> Result<usize, JsError> {
        drain_microtasks(&mut self.realm.vm, &mut self.host, MICROTASK_STEPS)
    }

    fn convert_out(&mut self, value: Value) -> JsValue {
        wind_to_v8(&mut self.realm.vm, &self.shared, value)
    }

    fn convert_in(&mut self, value: &JsValue) -> Value {
        v8_to_wind(&mut self.realm.vm, &self.shared, value)
    }

    fn marshal(&mut self, value: Value, by_value: bool) -> Result<JsValue, RuntimeError> {
        if !by_value {
            return Ok(self.convert_out(value));
        }
        let json = json_stringify_value(value, &self.realm.vm.heap, &self.realm.vm.atoms, None)
            .map_err(|e| RuntimeError::from_js(&e, None))?;
        Ok(JsValue::from_str(&by_value_envelope(json.as_deref())))
    }
}

struct FrameRealm {
    window: JsValue,
    realm: V8Realm,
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
    page: V8Realm,
    frames: HashMap<String, FrameRealm>,
    store: StoreBridge,
    cycle: CycleState,
}

impl V8Runtime {
    fn new() -> Result<Self, RuntimeError> {
        let target: JsValue = js_sys::global().into();
        Ok(Self {
            page: V8Realm::build(target)?,
            frames: HashMap::new(),
            store: StoreBridge::default(),
            cycle: CycleState::default(),
        })
    }

    fn realm_mut(&mut self, key: &RealmKey) -> Option<&mut V8Realm> {
        match key {
            RealmKey::Page => Some(&mut self.page),
            RealmKey::Frame(id) => self.frames.get_mut(id).map(|frame| &mut frame.realm),
        }
    }

    fn ensure_frame(
        &mut self,
        frame_id: &str,
        window: &JsValue,
    ) -> Result<&mut V8Realm, RuntimeError> {
        let stale = match self.frames.get(frame_id) {
            Some(frame) => !Object::is(&frame.window, window),
            None => true,
        };
        if stale {
            let realm = V8Realm::build(window.clone())?;
            self.frames.insert(
                frame_id.to_owned(),
                FrameRealm {
                    window: window.clone(),
                    realm,
                },
            );
        }
        self.frames
            .get_mut(frame_id)
            .map(|frame| &mut frame.realm)
            .ok_or_else(RuntimeError::busy)
    }

    fn collect_all(&mut self) -> usize {
        let mut swept = 0;
        swept += swept_of(&mut self.page);
        for frame in self.frames.values_mut() {
            swept += swept_of(&mut frame.realm);
        }
        swept
    }

    fn alloc_count(&self) -> u64 {
        let mut total = self.page.realm.vm.heap.alloc_count();
        for frame in self.frames.values() {
            total += frame.realm.realm.vm.heap.alloc_count();
        }
        total
    }

    fn live_bytes(&self) -> usize {
        let mut total = self.page.realm.vm.heap.live_bytes();
        for frame in self.frames.values() {
            total += frame.realm.realm.vm.heap.live_bytes();
        }
        total
    }

    fn threshold(&self) -> usize {
        let mut total = self.page.realm.vm.heap.gc_threshold();
        for frame in self.frames.values() {
            total += frame.realm.realm.vm.heap.gc_threshold();
        }
        total
    }
}

fn swept_of(realm: &mut V8Realm) -> usize {
    let before = realm.realm.vm.heap.gc_count();
    let _ = realm.realm.vm.collect_garbage(&mut realm.host);
    usize::from(realm.realm.vm.heap.gc_count() > before)
}

thread_local! {
    static RUNTIME: RefCell<Option<V8Runtime>> = const { RefCell::new(None) };
    static REJECTION_HOOK: RefCell<Option<JsValue>> = const { RefCell::new(None) };
}

fn with_runtime<T>(
    run: impl FnOnce(&mut V8Runtime) -> Result<T, RuntimeError>,
) -> Result<T, RuntimeError> {
    RUNTIME.with(|cell| {
        let mut slot = cell.try_borrow_mut().map_err(|_| RuntimeError::busy())?;
        if slot.is_none() {
            *slot = Some(V8Runtime::new()?);
        }
        let runtime = slot.as_mut().ok_or_else(RuntimeError::busy)?;
        run(runtime)
    })
}

pub(crate) fn fire_rejection(kind: &str, promise: JsValue, reason: JsValue) {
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
    with_runtime(|runtime| {
        let value = runtime
            .page
            .eval_source(src, false)
            .map_err(|e| match url {
                Some(url) => RuntimeError::from_js(&e, Some((src, url))),
                None => RuntimeError::from_js(&e, None),
            })?;
        Ok(runtime.page.convert_out(value))
    })
}

pub(crate) fn evaluate_module(
    entry_url: &str,
    loader: &mut dyn wind::module::runtime::ModuleSourceLoader,
) -> Result<JsValue, String> {
    with_runtime(|runtime| {
        let realm = &mut runtime.page;
        let mut module_runtime = wind::module::runtime::ModuleRuntime::new();
        let namespace = module_runtime
            .load_and_evaluate(&mut realm.realm, loader, entry_url)
            .map_err(|error| RuntimeError::from_js(&error, None))?;
        let keys = wind::vm::own_enumerable_keys(&mut realm.realm.vm, &mut realm.host, namespace)
            .map_err(|error| RuntimeError::from_js(&error, None))?;
        let object = Object::new();
        for key in keys {
            let value = wind::vm::get_element(&mut realm.realm.vm, &mut realm.host, namespace, key)
                .map_err(|error| RuntimeError::from_js(&error, None))?;
            let key_js = realm.convert_out(key);
            let value_js = realm.convert_out(value);
            let _ = Reflect::set(&object, &key_js, &value_js);
        }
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
    with_runtime(|runtime| {
        let mut steps = runtime
            .page
            .drain()
            .map_err(|e| RuntimeError::from_js(&e, None))?;
        for frame in runtime.frames.values_mut() {
            steps += frame
                .realm
                .drain()
                .map_err(|e| RuntimeError::from_js(&e, None))?;
        }
        Ok(steps)
    })
}

pub(crate) fn release_frame_realm(frame_id: &str) -> bool {
    RUNTIME.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return false;
        };
        slot.as_mut()
            .is_some_and(|runtime| runtime.frames.remove(frame_id).is_some())
    })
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

fn host_promise(realm: &V8Realm, id: wind::value::ObjectId) -> Option<JsValue> {
    let raw = realm.realm.vm.heap.header(id).host_handle().raw();
    let stored = realm.shared.borrow().lookup(raw)?;
    stored.is_instance_of::<Promise>().then_some(stored)
}

fn wait_kind(realm: &V8Realm, value: Value) -> Option<WaitKind> {
    let id = value.as_object()?;
    match realm.realm.vm.heap.kind_of(id) {
        wind::heap::ObjectKind::Promise => Some(WaitKind::Wind),
        wind::heap::ObjectKind::Host => host_promise(realm, id).map(WaitKind::V8),
        _ => None,
    }
}

fn prepare_realm_result(
    runtime: &mut V8Runtime,
    key: RealmKey,
    value: Value,
    await_promise: bool,
    by_value: bool,
) -> Result<Prepared, RuntimeError> {
    let realm = runtime.realm_mut(&key).ok_or_else(RuntimeError::busy)?;
    if await_promise {
        if let Some(kind) = wait_kind(realm, value) {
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
    let marshaled = realm.marshal(value, by_value)?;
    Ok(Prepared::Ready(marshaled))
}

fn eval_into_runtime(
    runtime: &mut V8Runtime,
    request: &EvalRequest,
) -> Result<Prepared, RuntimeError> {
    let key = match &request.frame {
        Some((frame_id, window)) => {
            runtime.ensure_frame(frame_id, window)?;
            RealmKey::Frame(frame_id.clone())
        }
        None => RealmKey::Page,
    };
    let realm = runtime.realm_mut(&key).ok_or_else(RuntimeError::busy)?;
    let value = realm
        .eval_source(&request.src, false)
        .map_err(|e| RuntimeError::from_js(&e, None))?;
    prepare_realm_result(runtime, key, value, request.await_promise, request.by_value)
}

fn call_into_runtime(
    runtime: &mut V8Runtime,
    request: &CallRequest,
) -> Result<Prepared, RuntimeError> {
    let key = match &request.frame {
        Some((frame_id, window)) => {
            runtime.ensure_frame(frame_id, window)?;
            RealmKey::Frame(frame_id.clone())
        }
        None => RealmKey::Page,
    };
    let realm = runtime.realm_mut(&key).ok_or_else(RuntimeError::busy)?;
    let fn_src = format!("({})", request.fn_src);
    let callee = realm
        .eval_source(&fn_src, false)
        .map_err(|e| RuntimeError::from_js(&e, None))?;
    if !wind::vm::is_callable(&realm.realm.vm, callee) {
        return Err(RuntimeError {
            kind: ErrorKind::TypeError,
            stack: "TypeError: callFunctionOn target is not a function".to_owned(),
        });
    }
    let use_global = request.frame.is_some() && request.this_v8.is_undefined();
    let this_wind = if use_global {
        realm
            .realm
            .vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object)
    } else {
        realm.convert_in(&request.this_v8)
    };
    let mut args = Vec::with_capacity(request.args_v8.length() as usize);
    for index in 0..request.args_v8.length() {
        args.push(realm.convert_in(&request.args_v8.get(index)));
    }
    let value = realm
        .realm
        .vm
        .call_value(callee, this_wind, &args, &mut realm.host)
        .map_err(|e| RuntimeError::from_js(&e, None))?;
    realm.drain().map_err(|e| RuntimeError::from_js(&e, None))?;
    prepare_realm_result(runtime, key, value, request.await_promise, request.by_value)
}

struct WindWait {
    key: RealmKey,
    shared: SharedRef,
    outcome: Rc<RefCell<Option<Result<JsValue, JsValue>>>>,
}

fn callback(
    value: JsValue,
    sink: &Rc<RefCell<Option<Result<JsValue, JsValue>>>>,
    ok: bool,
) -> JsValue {
    *sink.borrow_mut() = Some(if ok { Ok(value) } else { Err(value) });
    JsValue::UNDEFINED
}

fn then_callback(sink: Rc<RefCell<Option<Result<JsValue, JsValue>>>>, ok: bool) -> JsValue {
    let closure = Closure::<dyn FnMut(JsValue) -> JsValue>::own_aborting(move |value| {
        callback(value, &sink, ok)
    });
    closure.into_js_value()
}

fn attach_outcome(promise: &JsValue, outcome: &Rc<RefCell<Option<Result<JsValue, JsValue>>>>) {
    let Ok(then) = Reflect::get(promise, &JsValue::from_str("then")) else {
        return;
    };
    let Some(then) = then.dyn_into::<Function>().ok() else {
        return;
    };
    let ok = then_callback(outcome.clone(), true);
    let err = then_callback(outcome.clone(), false);
    let args = Array::new();
    args.push(&ok);
    args.push(&err);
    let _ = Reflect::apply(&then, promise, &args);
}

fn start_wind_wait(
    realm: &mut V8Realm,
    key: RealmKey,
    value: Value,
) -> Result<WindWait, RuntimeError> {
    let outcome: Rc<RefCell<Option<Result<JsValue, JsValue>>>> = Rc::new(RefCell::new(None));
    let resolvers = Promise::with_resolvers::<JsValue, JsValue>();
    let promise: Promise = resolvers.promise();
    let promise_js: JsValue = promise.into();
    attach_outcome(&promise_js, &outcome);
    let resolve_js: JsValue = resolvers.resolve().into();
    let reject_js: JsValue = resolvers.reject().into();
    let resolve_w = realm.convert_in(&resolve_js);
    let reject_w = realm.convert_in(&reject_js);
    let then_atom = realm.realm.vm.atoms.intern("then");
    let then_w = wind::vm::get_property(&mut realm.realm.vm, &mut realm.host, value, then_atom)
        .map_err(|e| RuntimeError::from_js(&e, None))?;
    realm
        .realm
        .vm
        .call_value(then_w, value, &[resolve_w, reject_w], &mut realm.host)
        .map_err(|e| RuntimeError::from_js(&e, None))?;
    let _ = realm.drain();
    let vm = std::mem::replace(&mut realm.realm.vm, Vm::new());
    if !park_vm(vm) {
        return Err(RuntimeError::busy());
    }
    Ok(WindWait {
        key,
        shared: realm.shared.clone(),
        outcome,
    })
}

fn pump_microtasks(shared: &SharedRef) {
    let Some(mut vm) = take_active_vm() else {
        return;
    };
    let mut host = WindBridgeHost::new(V8Host::from_shared(shared.clone()));
    let _ = drain_microtasks(&mut vm, &mut host, MICROTASK_STEPS);
    return_active_vm(vm);
}

async fn drive_prepared(prepared: Prepared) -> Result<JsValue, RuntimeError> {
    match prepared {
        Prepared::Ready(value) => Ok(value),
        Prepared::WaitV8 {
            key,
            promise,
            by_value,
        } => {
            let outcome = wasm_bindgen_futures::JsFuture::from(Promise::from(promise)).await;
            let value = outcome.map_err(|error| RuntimeError::from_v8(&error))?;
            if !by_value {
                return Ok(value);
            }
            with_runtime(|runtime| {
                let realm = runtime.realm_mut(&key).ok_or_else(RuntimeError::busy)?;
                let wind_value = realm.convert_in(&value);
                realm.marshal(wind_value, true)
            })
        }
        Prepared::WaitWind {
            key,
            value,
            by_value,
        } => {
            let wait = with_runtime(|runtime| {
                let realm = runtime.realm_mut(&key).ok_or_else(RuntimeError::busy)?;
                start_wind_wait(realm, key, value)
            })?;
            let settled = wait.outcome.borrow().is_some();
            if !settled {
                let _ = wasm_bindgen_futures::JsFuture::from(Promise::resolve(&JsValue::UNDEFINED))
                    .await;
            }
            while wait.outcome.borrow().is_none() {
                pump_microtasks(&wait.shared);
                if wait.outcome.borrow().is_some() {
                    break;
                }
                let _ = wasm_bindgen_futures::JsFuture::from(Promise::resolve(&JsValue::UNDEFINED))
                    .await;
            }
            with_runtime(|runtime| {
                let realm = runtime
                    .realm_mut(&wait.key)
                    .ok_or_else(RuntimeError::busy)?;
                if let Some(vm) = take_active_vm() {
                    realm.realm.vm = vm;
                }
                let outcome = wait.outcome.borrow_mut().take();
                match outcome {
                    Some(Ok(value)) => {
                        let wind_value = realm.convert_in(&value);
                        realm.marshal(wind_value, by_value)
                    }
                    Some(Err(error)) => Err(RuntimeError::from_v8(&error)),
                    None => Err(RuntimeError::busy()),
                }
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
        let prepared = with_runtime(|runtime| eval_into_runtime(runtime, &request))?;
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
        let prepared = with_runtime(|runtime| call_into_runtime(runtime, &request))?;
        drive_prepared(prepared).await
    })
}

pub(crate) fn cycle_collect(idle_skip: bool) -> f64 {
    with_runtime(|runtime| {
        if idle_skip && runtime.cycle.last_alloc == Some(runtime.alloc_count()) {
            runtime.cycle.skipped += 1;
            return Ok(0.0);
        }
        let started = js_sys::Date::now();
        let swept = runtime.collect_all() as u64;
        runtime.cycle.runs += 1;
        runtime.cycle.dead += swept;
        runtime.cycle.last_alloc = Some(runtime.alloc_count());
        let elapsed = (js_sys::Date::now() - started).max(0.0);
        runtime.cycle.last_ms = elapsed;
        Ok(elapsed)
    })
    .unwrap_or(0.0)
}

pub(crate) fn cycle_stats() -> String {
    with_runtime(|runtime| {
        let cycle = &runtime.cycle;
        Ok(format!(
            "{{\"ccRuns\":{},\"ccGrayPins\":0,\"ccWeakV8\":0,\"ccDeadV8\":{},\"ccWeakened\":0,\"ccRevoked\":0,\"ccDeadReads\":0,\"ccLastMs\":{},\"ccSkipped\":{},\"ccCarried\":0}}",
            cycle.runs, cycle.dead, cycle.last_ms, cycle.skipped
        ))
    })
    .unwrap_or_else(|error| crate::js::wind_wasm_exports::error_report_json(&crate::js::wind_runtime::RuntimeError {
        kind: error.kind,
        stack: error.stack,
    }))
}

pub(crate) fn force_collect() -> String {
    with_runtime(|runtime| {
        let before = runtime.live_bytes();
        let _ = runtime.collect_all();
        let after = runtime.live_bytes();
        let threshold = runtime.threshold();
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
        let chunk_count = runtime.page.realm.vm.chunks.len();
        for index in 1..=chunk_count {
            let Some(raw) = NonZeroU32::new(index as u32) else {
                break;
            };
            let _ = evict_chunk(&mut runtime.page.realm.vm.chunks, ChunkId::new(raw), store);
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
    let _ = with_runtime(|runtime| {
        runtime.store.set(min_bytes, callbacks);
        Ok(())
    });
    crate::swap_alloc::set_hook(Some(pressure_round));
}

pub(crate) fn code_stats() -> String {
    with_runtime(|runtime| {
        let store = &runtime.store;
        let reads = store.reads.get();
        let failures = store.failures.get();
        let flushes = store.flushes.get();
        Ok(format!(
            "{{\"blocks\":0,\"blocksRun\":0,\"sourceTexts\":0,\"sourceBytes\":0,\"sourceSwappedTexts\":0,\"sourceSwappedBytes\":0,\"sourceReads\":0,\"storeFailures\":{failures},\"swappedBlocks\":0,\"swappedBytes\":0,\"bytecodeReads\":{reads},\"flushes\":{flushes},\"flushableBlocks\":0,\"forcedRounds\":0,\"packedBytes\":0,\"expandedBytes\":0,\"icBytes\":0,\"sourceMapBytes\":0,\"otherBytes\":0,\"bodiesSwapped\":0,\"bodyFaults\":{failures},\"bodyRecords\":0,\"bodyRecordBytes\":0,\"bodySkips\":0}}"
        ))
    })
    .unwrap_or_else(|error| crate::js::wind_wasm_exports::error_report_json(&crate::js::wind_runtime::RuntimeError {
        kind: error.kind,
        stack: error.stack,
    }))
}
