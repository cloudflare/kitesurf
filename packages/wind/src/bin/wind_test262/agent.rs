// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Filesystem module host for dynamic import and the Test262 `$262.agent` host.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rustc_hash::FxHashMap;
use wind::builtins::promise::drain_microtasks;
use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::module::runtime::ModuleRuntime;
use wind::realm::Realm;
use wind::value::{ObjectId, ShapeId, Value};
use wind::vm::{NativeFnPtr, Vm, get_element, get_property, set_element};
use wind::SlabClass;

use crate::realms::{FsModuleLoader, RealmHost, arg, js_string, string_arg, value_text};

const MICROTASK_STEPS: usize = 1024;

thread_local! {
    static MODULE_SESSION: RefCell<Option<ModuleSession>> = const { RefCell::new(None) };
    static STORE: RefCell<Option<Arc<AgentShared>>> = const { RefCell::new(None) };
    static SAB_IDS: RefCell<FxHashMap<u32, u32>> = RefCell::new(FxHashMap::default());
    static THREAD_SENDERS: RefCell<Vec<Sender<BroadcastMsg>>> = const { RefCell::new(Vec::new()) };
    static IN_AGENT_THREAD: Cell<bool> = const { Cell::new(false) };
    static AGENT_LEFT: Cell<bool> = const { Cell::new(false) };
    static ORIGINAL_PROMISE: Cell<Option<Value>> = const { Cell::new(None) };
}

/// Records the realm's intrinsic `Promise` for source-text dynamic import.
pub fn set_original_promise(value: Value) {
    ORIGINAL_PROMISE.with(|slot| slot.set(Some(value)));
}

struct ModuleSession {
    runtime: ModuleRuntime,
    loader: FsModuleLoader,
}

/// Starts a fresh per-test script module session rooted at `entry_url`.
pub fn begin_module_session(entry_url: String, entry_source: String) {
    MODULE_SESSION.with(|cell| {
        *cell.borrow_mut() = Some(ModuleSession {
            runtime: ModuleRuntime::new(),
            loader: FsModuleLoader {
                entry_url,
                entry_source,
            },
        });
    });
}

/// Drops any script module session left for the current test.
pub fn clear_module_session() {
    MODULE_SESSION.with(|cell| *cell.borrow_mut() = None);
}

/// Evaluates `import(specifier, options)` for script-mode code.
pub fn host_import_dynamic(vm: &mut Vm, spec: Value, opts: Value) -> Result<ObjectId, JsError> {
    let session = MODULE_SESSION.with(|cell| cell.borrow_mut().take());
    let Some(mut session) = session else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "module resolution is not available",
        ));
    };
    let placeholder = Vm::new();
    let taken = std::mem::replace(vm, placeholder);
    let intrinsics = taken.intrinsics;
    let mut realm = Realm {
        vm: taken,
        intrinsics,
    };
    let referrer = session.loader.entry_url.clone();
    let promise_atom = realm.vm.atoms.intern("Promise");
    let saved_promise = realm.vm.global_binding(promise_atom);
    if let Some(original) = ORIGINAL_PROMISE.with(|slot| slot.get()) {
        realm.vm.declare_global(promise_atom, original, true);
    }
    let saved_exec = crate::realms::suspend_exec_state(&mut realm.vm);
    let result = session.runtime.dynamic_import(
        &mut realm,
        &mut session.loader,
        Some(&referrer),
        spec,
        opts,
    );
    crate::realms::resume_exec_state(&mut realm.vm, saved_exec);
    if let Some(binding) = saved_promise {
        realm
            .vm
            .declare_global(promise_atom, binding.value, binding.defined);
    }
    *vm = realm.vm;
    MODULE_SESSION.with(|cell| *cell.borrow_mut() = Some(session));
    let value = result?;
    value.as_object().ok_or_else(|| {
        JsError::new(
            ErrorKind::InternalError,
            "dynamic import did not return a promise",
        )
    })
}

#[derive(Clone)]
struct BroadcastMsg {
    sid: u32,
    len: usize,
}

enum WaitState {
    Pending,
    Woken,
    TimedOut,
}

struct WaitEntry {
    state: Mutex<WaitState>,
    cv: Condvar,
}

struct SharedState {
    next_id: u32,
    buffers: FxHashMap<u32, Vec<u8>>,
    waiters: Vec<(u32, usize, Arc<WaitEntry>)>,
    reports: VecDeque<String>,
    closed: bool,
}

struct AgentShared {
    inner: Mutex<SharedState>,
    glock: AtomicBool,
}

impl AgentShared {
    fn new() -> Self {
        Self {
            inner: Mutex::new(SharedState {
                next_id: 1,
                buffers: FxHashMap::default(),
                waiters: Vec::new(),
                reports: VecDeque::new(),
                closed: false,
            }),
            glock: AtomicBool::new(false),
        }
    }

    fn lock(&self) {
        while self
            .glock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::thread::yield_now();
        }
    }

    fn unlock(&self) {
        self.glock.store(false, Ordering::Release);
    }

    fn close(&self) {
        let mut state = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        state.closed = true;
        for (_, _, entry) in &state.waiters {
            let mut guard = entry.state.lock().unwrap_or_else(|p| p.into_inner());
            if matches!(*guard, WaitState::Pending) {
                *guard = WaitState::TimedOut;
                entry.cv.notify_all();
            }
        }
    }

    fn wait(&self, sid: u32, slot: usize, timeout: Option<Duration>) -> &'static str {
        if timeout.is_some_and(|duration| duration.is_zero()) {
            return "timed-out";
        }
        let entry = Arc::new(WaitEntry {
            state: Mutex::new(WaitState::Pending),
            cv: Condvar::new(),
        });
        {
            let mut state = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if state.closed {
                return "timed-out";
            }
            state.waiters.push((sid, slot, Arc::clone(&entry)));
        }
        let mut guard = entry.state.lock().unwrap_or_else(|p| p.into_inner());
        let woken = match timeout {
            None => {
                while matches!(*guard, WaitState::Pending) {
                    guard = entry.cv.wait(guard).unwrap_or_else(|p| p.into_inner());
                }
                matches!(*guard, WaitState::Woken)
            }
            Some(duration) => {
                let deadline = Instant::now() + duration;
                loop {
                    match *guard {
                        WaitState::Woken => break true,
                        WaitState::TimedOut => break false,
                        WaitState::Pending => {
                            let now = Instant::now();
                            if now >= deadline {
                                *guard = WaitState::TimedOut;
                                break false;
                            }
                            let (next, wait) = entry
                                .cv
                                .wait_timeout(guard, deadline - now)
                                .unwrap_or_else(|p| p.into_inner());
                            guard = next;
                            if wait.timed_out() && matches!(*guard, WaitState::Pending) {
                                *guard = WaitState::TimedOut;
                                break false;
                            }
                        }
                    }
                }
            }
        };
        drop(guard);
        if woken { "ok" } else { "timed-out" }
    }

    fn notify(&self, sid: u32, slot: usize, limit: usize) -> usize {
        let mut state = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if state.closed {
            return 0;
        }
        let mut woken = 0usize;
        for (entry_sid, entry_slot, entry) in &state.waiters {
            if woken >= limit {
                break;
            }
            if *entry_sid != sid || *entry_slot != slot {
                continue;
            }
            let mut guard = entry.state.lock().unwrap_or_else(|p| p.into_inner());
            if matches!(*guard, WaitState::Pending) {
                *guard = WaitState::Woken;
                entry.cv.notify_one();
                woken += 1;
            }
        }
        state.waiters.retain(|(_, _, entry)| {
            matches!(
                *entry.state.lock().unwrap_or_else(|p| p.into_inner()),
                WaitState::Pending
            )
        });
        woken
    }
}

fn current_store() -> Option<Arc<AgentShared>> {
    STORE.with(|cell| cell.borrow().clone())
}

/// Installs a fresh agent store for a script test.
pub fn begin_main_test() {
    finish_test();
    STORE.with(|cell| *cell.borrow_mut() = Some(Arc::new(AgentShared::new())));
}

/// Closes agent threads and releases the per-test store.
pub fn finish_test() {
    THREAD_SENDERS.with(|senders| senders.borrow_mut().clear());
    let store = STORE.with(|cell| cell.borrow_mut().take());
    if let Some(store) = store {
        store.close();
    }
    SAB_IDS.with(|ids| ids.borrow_mut().clear());
    IN_AGENT_THREAD.with(|flag| flag.set(false));
    AGENT_LEFT.with(|flag| flag.set(false));
}

fn monotonic_ms() -> f64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

fn to_f64(value: Value) -> f64 {
    if let Some(int) = value.as_i32() {
        f64::from(int)
    } else {
        value.as_f64().unwrap_or(0.0)
    }
}

fn install_native(vm: &mut Vm, name: &str, func: NativeFnPtr) {
    let atom = vm.atoms.intern(name);
    let value = vm.register_native(atom, func);
    vm.declare_global(atom, value, true);
}

/// Registers host natives and evaluates the `$262.agent` setup for one VM.
pub fn install_agent(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    let dollar = vm.atoms.intern("$262");
    if vm
        .global_binding(dollar)
        .filter(|binding| binding.defined)
        .is_none()
    {
        let value = vm.alloc_plain_object(SlabClass::Class2, ShapeId::EMPTY);
        vm.native_objects.push(value);
        vm.declare_global(dollar, value, true);
    }
    install_native(vm, "__ks_agent_start_thread", start_thread_native);
    install_native(vm, "__ks_agent_broadcast", broadcast_native);
    install_native(vm, "__ks_agent_report", report_native);
    install_native(vm, "__ks_agent_get_report", get_report_native);
    install_native(vm, "__ks_agent_leaving", leaving_native);
    install_native(vm, "__ks_agent_sleep", sleep_native);
    install_native(vm, "__ks_agent_pause", pause_native);
    install_native(vm, "__ks_agent_monotonic_now", monotonic_native);
    install_native(vm, "__ks_bind_sab", bind_sab_native);
    install_native(vm, "__ks_sab_shared_id", sab_shared_id_native);
    install_native(vm, "__ks_shared_lock", shared_lock_native);
    install_native(vm, "__ks_shared_unlock", shared_unlock_native);
    install_native(vm, "__ks_shared_pull", shared_pull_native);
    install_native(vm, "__ks_shared_push", shared_push_native);
    install_native(vm, "__ks_shared_wait", shared_wait_native);
    install_native(vm, "__ks_shared_notify", shared_notify_native);
    vm.eval_source(AGENT_SETUP_SCRIPT, host)?;
    Ok(())
}

fn sab_object_key(value: Value) -> Option<u32> {
    value.as_object().map(|id| id.raw())
}

fn byte_view(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, sab: Value) -> Result<Value, JsError> {
    let atom = vm.atoms.intern("Uint8Array");
    let ctor = vm
        .global_binding(atom)
        .filter(|binding| binding.defined)
        .ok_or_else(|| JsError::new(ErrorKind::TypeError, "Uint8Array is missing"))?
        .value;
    let view = vm.construct_value(host, ctor, &[sab])?;
    vm.native_objects.push(view);
    Ok(view)
}

fn view_len(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, view: Value) -> Result<usize, JsError> {
    let atom = vm.atoms.intern("length");
    Ok(get_property(vm, host, view, atom)?
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize)
}

fn read_view(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    view: Value,
    len: usize,
) -> Result<Vec<u8>, JsError> {
    let mut out = Vec::with_capacity(len);
    for index in 0..len {
        let value = get_element(vm, host, view, Value::from_i32(index as i32))?;
        out.push(value.as_i32().unwrap_or(0) as u8);
    }
    Ok(out)
}

fn write_view(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    view: Value,
    bytes: &[u8],
) -> Result<(), JsError> {
    for (index, byte) in bytes.iter().enumerate() {
        let _ = set_element(
            vm,
            host,
            view,
            Value::from_i32(index as i32),
            Value::from_i32(i32::from(*byte)),
            false,
        )?;
    }
    Ok(())
}

fn start_thread_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let script = string_arg(vm, args, 0)?;
    let shared = current_store()
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "agent store is not initialized"))?;
    let (sender, receiver) = mpsc::channel::<BroadcastMsg>();
    THREAD_SENDERS.with(|senders| senders.borrow_mut().push(sender));
    std::thread::Builder::new()
        .stack_size(4 * 1024 * 1024)
        .spawn(move || run_agent_thread(shared, receiver, script))
        .map_err(|_| JsError::new(ErrorKind::InternalError, "cannot start agent thread"))?;
    Ok(Value::UNDEFINED)
}

fn run_agent_thread(shared: Arc<AgentShared>, receiver: Receiver<BroadcastMsg>, script: String) {
    STORE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&shared)));
    SAB_IDS.with(|ids| ids.borrow_mut().clear());
    IN_AGENT_THREAD.with(|flag| flag.set(true));
    AGENT_LEFT.with(|flag| flag.set(false));
    let mut host = RealmHost;
    let Ok(mut realm) = Realm::new() else {
        return;
    };
    if install_agent(&mut realm.vm, &mut host).is_err() {
        return;
    }
    let wrapped = format!("(function(){{\n{script}\n}})();");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        realm.vm.eval_source(&wrapped, &mut host)
    }));
    if outcome.is_err() {
        return;
    }
    let has_callback = realm
        .vm
        .eval_source("typeof __ks_agent_cb === 'function'", &mut host)
        .ok()
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if !has_callback {
        return;
    }
    while !AGENT_LEFT.with(|flag| flag.get()) {
        let Ok(message) = receiver.recv() else {
            break;
        };
        let code = format!("__ks_agent_receive({}, {})", message.sid, message.len);
        if realm.vm.eval_source(&code, &mut host).is_err() {
            break;
        }
        if shared
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .closed
        {
            break;
        }
    }
}

fn broadcast_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let sender_count = THREAD_SENDERS.with(|senders| senders.borrow().len());
    if sender_count == 0 {
        return Ok(Value::UNDEFINED);
    }
    let sab = arg(args, 0);
    let Some(shared) = current_store() else {
        return Ok(Value::UNDEFINED);
    };
    let view = byte_view(vm, host, sab)?;
    let len = view_len(vm, host, view)?;
    let bytes = read_view(vm, host, view, len)?;
    let sid = if let Some(sab_key) = sab_object_key(sab) {
        let existing = SAB_IDS.with(|ids| ids.borrow().get(&sab_key).copied());
        match existing {
            Some(sid) => sid,
            None => {
                let sid = {
                    let mut state = shared.inner.lock().unwrap_or_else(|p| p.into_inner());
                    let sid = state.next_id.max(1);
                    state.next_id = sid.wrapping_add(1).max(1);
                    sid
                };
                SAB_IDS.with(|ids| ids.borrow_mut().insert(sab_key, sid));
                sid
            }
        }
    } else {
        let mut state = shared.inner.lock().unwrap_or_else(|p| p.into_inner());
        let sid = state.next_id.max(1);
        state.next_id = sid.wrapping_add(1).max(1);
        sid
    };
    {
        let mut state = shared.inner.lock().unwrap_or_else(|p| p.into_inner());
        state.buffers.insert(sid, bytes);
    }
    let message = BroadcastMsg { sid, len };
    THREAD_SENDERS.with(|senders| {
        for sender in senders.borrow().iter() {
            let _ = sender.send(message.clone());
        }
    });
    Ok(Value::UNDEFINED)
}

fn report_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = value_text(vm, arg(args, 0)).unwrap_or_default();
    if let Some(store) = current_store() {
        let mut state = store.inner.lock().unwrap_or_else(|p| p.into_inner());
        state.reports.push_back(text);
    }
    Ok(Value::UNDEFINED)
}

fn get_report_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let next = current_store().and_then(|store| {
        let mut state = store.inner.lock().unwrap_or_else(|p| p.into_inner());
        state.reports.pop_front()
    });
    match next {
        Some(text) => Ok(js_string(vm, &text)),
        None => Ok(Value::NULL),
    }
}

fn leaving_native(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if IN_AGENT_THREAD.with(|flag| flag.get()) {
        AGENT_LEFT.with(|flag| flag.set(true));
    }
    Ok(Value::UNDEFINED)
}

fn sleep_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let _ = drain_microtasks(vm, host, MICROTASK_STEPS);
    let ms = to_f64(arg(args, 0)).max(0.0).min(1000.0);
    if ms >= 1.0 {
        std::thread::sleep(Duration::from_millis(ms as u64));
    } else if ms > 0.0 {
        std::thread::sleep(Duration::from_micros((ms * 1000.0) as u64));
    }
    Ok(Value::UNDEFINED)
}

fn pause_native(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ms = to_f64(arg(args, 0)).max(0.0).min(1000.0);
    if ms > 0.0 {
        std::thread::sleep(Duration::from_secs_f64(ms / 1000.0));
    }
    Ok(Value::UNDEFINED)
}

fn monotonic_native(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_f64(monotonic_ms()))
}

fn bind_sab_native(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let (Some(key), Some(sid)) = (sab_object_key(arg(args, 0)), arg(args, 1).as_i32()) {
        SAB_IDS.with(|ids| ids.borrow_mut().insert(key, sid as u32));
    }
    Ok(Value::UNDEFINED)
}

fn sab_shared_id_native(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let sid = sab_object_key(arg(args, 0))
        .and_then(|key| SAB_IDS.with(|ids| ids.borrow().get(&key).copied()))
        .map_or(-1, |sid| sid as i32);
    Ok(Value::from_i32(sid))
}

fn shared_lock_native(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(store) = current_store() {
        store.lock();
    }
    Ok(Value::UNDEFINED)
}

fn shared_unlock_native(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(store) = current_store() {
        store.unlock();
    }
    Ok(Value::UNDEFINED)
}

fn shared_pull_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    std::thread::yield_now();
    let sid = arg(args, 0).as_i32().unwrap_or(-1) as u32;
    let view = arg(args, 1);
    let bytes = current_store().and_then(|store| {
        let state = store.inner.lock().unwrap_or_else(|p| p.into_inner());
        state.buffers.get(&sid).cloned()
    });
    if let Some(bytes) = bytes {
        let len = view_len(vm, host, view)?;
        let count = bytes.len().min(len);
        write_view(vm, host, view, &bytes[..count])?;
    }
    Ok(Value::UNDEFINED)
}

fn shared_push_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let sid = arg(args, 0).as_i32().unwrap_or(-1) as u32;
    let view = arg(args, 1);
    let len = view_len(vm, host, view)?;
    let bytes = read_view(vm, host, view, len)?;
    if let Some(store) = current_store() {
        let mut state = store.inner.lock().unwrap_or_else(|p| p.into_inner());
        state.buffers.insert(sid, bytes);
    }
    Ok(Value::UNDEFINED)
}

fn shared_wait_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let sid = arg(args, 0).as_i32().unwrap_or(-1) as u32;
    let slot = arg(args, 1).as_i32().unwrap_or(0).max(0) as usize;
    let timeout_ms = to_f64(arg(args, 2));
    let timeout = if timeout_ms.is_finite() {
        let clamped = timeout_ms.max(0.0).min(86_400_000.0);
        Some(Duration::from_secs_f64(clamped / 1000.0))
    } else {
        None
    };
    let outcome = match current_store() {
        Some(store) => store.wait(sid, slot, timeout),
        None => "timed-out",
    };
    Ok(js_string(vm, outcome))
}

fn shared_notify_native(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let sid = arg(args, 0).as_i32().unwrap_or(-1) as u32;
    let slot = arg(args, 1).as_i32().unwrap_or(0).max(0) as usize;
    let limit = to_f64(arg(args, 2));
    let limit = if limit.is_nan() || limit <= 0.0 {
        0
    } else if limit.is_infinite() || limit >= usize::MAX as f64 {
        usize::MAX
    } else {
        limit as usize
    };
    let woken = current_store().map_or(0, |store| store.notify(sid, slot, limit));
    Ok(Value::from_i32(woken as i32))
}

const AGENT_SETUP_SCRIPT: &str = r#"
if (typeof $262.agent === "undefined") { $262.agent = {}; }
var __ks_orig = {
  load: Atomics.load, store: Atomics.store, add: Atomics.add, sub: Atomics.sub,
  and: Atomics.and, or: Atomics.or, xor: Atomics.xor, exchange: Atomics.exchange,
  compareExchange: Atomics.compareExchange, wait: Atomics.wait, notify: Atomics.notify
};
var __ks_views = new WeakMap();
var __ks_sids = new WeakMap();
var __ks_same_agents = [];
var __ks_current_agent = null;
var __ks_agent_cb = null;
function __ks_view_of(buf) {
  var view = __ks_views.get(buf);
  if (view === undefined) { view = new Uint8Array(buf); __ks_views.set(buf, view); }
  return view;
}
function __ks_sid_of(sab) {
  if (sab === null || sab === undefined) return -1;
  var sid = __ks_sids.get(sab);
  if (sid === undefined) {
    sid = __ks_sab_shared_id(sab);
    if (sid >= 0) __ks_sids.set(sab, sid);
  }
  return sid;
}
function __ks_slot_of(ta, index) {
  var n = Number(index);
  if (n !== n) n = 0;
  n = n < 0 ? Math.ceil(n) : Math.floor(n);
  return ta.byteOffset + n * ta.BYTES_PER_ELEMENT;
}
function __ks_wrap_method(name, arity, mode) {
  var orig = __ks_orig[name];
  var wrapper;
  if (mode === "load") {
    wrapper = (ta, index) => {
      var sid = bytes_sid(ta);
      if (sid < 0) return orig(ta, index);
      var buf = ta.buffer;
      __ks_shared_pull(sid, __ks_view_of(buf));
      return orig(ta, index);
    };
  } else {
    wrapper = (...args) => {
      var ta = args[0];
      var sid = bytes_sid(ta);
      if (sid < 0) return orig.apply(undefined, args);
      var buf = ta.buffer;
      var view = __ks_view_of(buf);
      __ks_shared_lock();
      try {
        __ks_shared_pull(sid, view);
        var result = orig.apply(undefined, args);
        __ks_shared_push(sid, view);
        return result;
      } finally {
        __ks_shared_unlock();
      }
    };
  }
  Object.defineProperty(wrapper, "name", { value: name, configurable: true });
  Object.defineProperty(wrapper, "length", { value: arity, configurable: true });
  Object.defineProperty(Atomics, name, { value: wrapper, writable: true, enumerable: false, configurable: true });
}
function bytes_sid(ta) {
  try {
    if (ta === null || ta === undefined || !ta.buffer) return -1;
    return __ks_sid_of(ta.buffer);
  } catch (e) {
    return -1;
  }
}
__ks_wrap_method("load", 2, "load");
__ks_wrap_method("store", 3, "mod");
__ks_wrap_method("add", 3, "mod");
__ks_wrap_method("sub", 3, "mod");
__ks_wrap_method("and", 3, "mod");
__ks_wrap_method("or", 3, "mod");
__ks_wrap_method("xor", 3, "mod");
__ks_wrap_method("exchange", 3, "mod");
__ks_wrap_method("compareExchange", 4, "mod");
var __ks_wait_wrapper = (ta, index, value, timeout) => {
  var sid = bytes_sid(ta);
  if (sid < 0) return __ks_orig.wait(ta, index, value, timeout);
  var buf = ta.buffer;
  var view = __ks_view_of(buf);
  __ks_shared_pull(sid, view);
  var probe = __ks_orig.wait(ta, index, value, timeout);
  if (probe !== "timed-out") return probe;
  var slot = __ks_slot_of(ta, index);
  var ms = timeout === undefined ? Infinity : Number(timeout);
  if (ms !== ms) ms = Infinity;
  if (ms < 0) ms = 0;
  return __ks_shared_wait(sid, slot, ms);
};
Object.defineProperty(__ks_wait_wrapper, "name", { value: "wait", configurable: true });
Object.defineProperty(__ks_wait_wrapper, "length", { value: 4, configurable: true });
Object.defineProperty(Atomics, "wait", { value: __ks_wait_wrapper, writable: true, enumerable: false, configurable: true });
var __ks_notify_wrapper = (ta, index, count) => {
  var sid = bytes_sid(ta);
  if (sid < 0) return __ks_orig.notify(ta, index, count);
  var buf = ta.buffer;
  var view = __ks_view_of(buf);
  __ks_shared_pull(sid, view);
  var got = __ks_orig.notify(ta, index, count);
  var slot = __ks_slot_of(ta, index);
  var ms = count === undefined ? Infinity : Number(count);
  if (ms !== ms) ms = 0;
  ms = ms < 0 ? 0 : Math.floor(ms);
  var remain = ms === Infinity ? Infinity : Math.max(0, ms - got);
  return got + __ks_shared_notify(sid, slot, remain);
};
Object.defineProperty(__ks_notify_wrapper, "name", { value: "notify", configurable: true });
Object.defineProperty(__ks_notify_wrapper, "length", { value: 3, configurable: true });
Object.defineProperty(Atomics, "notify", { value: __ks_notify_wrapper, writable: true, enumerable: false, configurable: true });
__ks_atomics_wait_helpers = (function() {
  var waiters = [];
  function resolveWaiter(waiter, outcome) {
    if (waiter.resolved) return;
    waiter.resolved = true;
    waiter.resolve(outcome);
  }
  return {
    create: function(buffer, index, timeout) {
      var cap = Promise.withResolvers();
      var waiter = { buffer: buffer, index: index, resolved: false, notified: false, resolve: cap.resolve };
      if (timeout === Infinity || timeout > 1000) {
        waiters.push(waiter);
        resolveWaiter(waiter, "ok");
        return cap.promise;
      }
      __ks_agent_pause(timeout);
      resolveWaiter(waiter, "timed-out");
      return cap.promise;
    },
    notify: function(buffer, index, count) {
      var woken = 0;
      for (var i = 0; i < waiters.length && woken < count; i++) {
        var waiter = waiters[i];
        if (!waiter.notified && waiter.buffer === buffer && waiter.index === index) {
          waiter.notified = true;
          resolveWaiter(waiter, "ok");
          woken++;
        }
      }
      if (woken > 0) { waiters = waiters.filter(function(w) { return !w.notified; }); }
      return woken;
    }
  };
})();
function __ks_agent_broadcast_same(sab) {
  var agents = __ks_same_agents;
  for (var i = 0; i < agents.length; i++) {
    var record = agents[i];
    if (typeof record.callback === "function") {
      __ks_current_agent = record;
      try { record.callback(sab); } finally { __ks_current_agent = null; }
    }
  }
}
function setTimeout(callback, delay) {
  queueMicrotask(function() { if (typeof callback === "function") { callback(); } });
  return 0;
}
function __ks_agent_receive(sid, len) {
  var sab = new SharedArrayBuffer(len);
  __ks_bind_sab(sab, sid);
  __ks_sids.set(sab, sid);
  var view = new Uint8Array(sab);
  __ks_views.set(sab, view);
  __ks_shared_pull(sid, view);
  if (typeof __ks_agent_cb === "function") { __ks_agent_cb(sab); }
  return 0;
}
if (typeof __ks_eval_script === "function") {
  $262.agent.start = function(script) {
    var source = String(script);
    if (source.indexOf("waitAsync") !== -1) {
      var record = { callback: null, left: false };
      __ks_same_agents.push(record);
      __ks_current_agent = record;
      try { __ks_eval_script("(function(){\n" + source + "\n})();"); }
      finally { __ks_current_agent = null; }
    } else {
      __ks_agent_start_thread(source);
    }
  };
}
$262.agent.broadcast = function(sab) {
  __ks_agent_broadcast(sab);
  __ks_agent_broadcast_same(sab);
};
$262.agent.receiveBroadcast = function(callback) {
  if (__ks_current_agent !== null) { __ks_current_agent.callback = callback; }
  else { __ks_agent_cb = callback; }
};
$262.agent.getReport = function() { return __ks_agent_get_report(); };
$262.agent.report = function(value) { __ks_agent_report(String(value)); };
$262.agent.leaving = function() {
  if (__ks_current_agent !== null) { __ks_current_agent.left = true; }
  __ks_agent_leaving();
};
$262.agent.sleep = function(ms) { __ks_agent_sleep(ms); };
$262.agent.monotonicNow = function() { return __ks_agent_monotonic_now(); };
"#;
