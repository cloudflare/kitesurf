// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-test module session: dynamic import queue, module entry and the job loop.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use wind::builtins::promise::drain_microtasks;
use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::module::runtime::{
    ImportProgress, ModuleId, ModuleRuntime, ModuleSourceLoader, error_value, import_request,
    take_thrown_value,
};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_property};

use crate::agent::MICROTASK_STEPS;
use crate::realms::{FsModuleLoader, RealmHost};

thread_local! {
    static MODULE_SESSION: RefCell<Option<ModuleSession>> = const { RefCell::new(None) };
    static IMPORT_QUEUE: RefCell<VecDeque<QueuedImport>> = const { RefCell::new(VecDeque::new()) };
    static ENTRY_URL: RefCell<String> = const { RefCell::new(String::new()) };
    static ORIGINAL_PROMISE: Cell<Option<Value>> = const { Cell::new(None) };
}

/// Records the realm's intrinsic `Promise` for source-text dynamic import.
pub fn set_original_promise(value: Value) {
    ORIGINAL_PROMISE.with(|slot| slot.set(Some(value)));
}

struct QueuedImport {
    referrer: String,
    specifier: String,
    module_type: Option<String>,
    promise: Value,
    resolve: Value,
    reject: Value,
}

struct ActiveImport {
    id: ModuleId,
    promise: Value,
    resolve: Value,
    reject: Value,
    waiting: Vec<Value>,
}

struct EntryState {
    id: ModuleId,
    outcome: Option<Result<Value, JsError>>,
    waiting: Vec<Value>,
}

struct ModuleSession {
    runtime: ModuleRuntime,
    loader: FsModuleLoader,
    active: Vec<ActiveImport>,
    entry: Option<EntryState>,
}

fn root_value(vm: &mut Vm, value: Value) {
    vm.native_objects.push(value);
}

fn unroot_value(vm: &mut Vm, value: Value) {
    if let Some(index) = vm
        .native_objects
        .iter()
        .rposition(|v| v.to_bits() == value.to_bits())
    {
        vm.native_objects.remove(index);
    }
}

fn unroot_three(vm: &mut Vm, promise: Value, resolve: Value, reject: Value) {
    unroot_value(vm, promise);
    unroot_value(vm, resolve);
    unroot_value(vm, reject);
}

fn promise_capability(vm: &mut Vm) -> Result<(Value, Value, Value), JsError> {
    let promise_atom = vm.atoms.intern("Promise");
    let ctor = vm
        .global_binding(promise_atom)
        .filter(|b| b.defined)
        .map(|b| b.value)
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "Promise constructor is missing"))?;
    root_value(vm, ctor);
    let wr_atom = vm.atoms.intern("withResolvers");
    let with_resolvers = match get_property(vm, &mut RealmHost, ctor, wr_atom) {
        Ok(value) => value,
        Err(error) => {
            unroot_value(vm, ctor);
            return Err(error);
        }
    };
    root_value(vm, with_resolvers);
    let cap = match vm.call_value(with_resolvers, ctor, &[], &mut RealmHost) {
        Ok(value) => value,
        Err(error) => {
            unroot_value(vm, ctor);
            unroot_value(vm, with_resolvers);
            return Err(error);
        }
    };
    root_value(vm, cap);
    let promise_field_atom = vm.atoms.intern("promise");
    let resolve_atom = vm.atoms.intern("resolve");
    let reject_atom = vm.atoms.intern("reject");
    let outcome = (|| -> Result<(Value, Value, Value), JsError> {
        let promise = get_property(vm, &mut RealmHost, cap, promise_field_atom)?;
        let resolve = get_property(vm, &mut RealmHost, cap, resolve_atom)?;
        let reject = get_property(vm, &mut RealmHost, cap, reject_atom)?;
        Ok((promise, resolve, reject))
    })();
    unroot_value(vm, ctor);
    unroot_value(vm, with_resolvers);
    unroot_value(vm, cap);
    let (promise, resolve, reject) = outcome?;
    root_value(vm, promise);
    root_value(vm, resolve);
    root_value(vm, reject);
    Ok((promise, resolve, reject))
}

fn reject_capability(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    reject: Value,
    error: &JsError,
) -> Result<(), JsError> {
    let reason = take_thrown_value(vm, error).unwrap_or_else(|| error_value(vm, error));
    vm.call_value(reject, Value::UNDEFINED, &[reason], host)
        .map(|_| ())
}

fn same_values(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|x| b.iter().any(|y| x.to_bits() == y.to_bits()))
        && b.iter()
            .all(|y| a.iter().any(|x| x.to_bits() == y.to_bits()))
}

/// Starts a fresh per-test script module session rooted at `entry_url`.
pub fn begin_module_session(entry_url: String, entry_source: String) {
    IMPORT_QUEUE.with(|queue| queue.borrow_mut().clear());
    ENTRY_URL.with(|url| *url.borrow_mut() = entry_url.clone());
    MODULE_SESSION.with(|cell| {
        *cell.borrow_mut() = Some(ModuleSession {
            runtime: ModuleRuntime::new(),
            loader: FsModuleLoader {
                entry_url,
                entry_source,
            },
            active: Vec::new(),
            entry: None,
        });
    });
}

/// Drops any script module session left for the current test.
pub fn clear_module_session() {
    MODULE_SESSION.with(|cell| *cell.borrow_mut() = None);
    ENTRY_URL.with(|url| url.borrow_mut().clear());
    IMPORT_QUEUE.with(|queue| queue.borrow_mut().clear());
}

/// Evaluates `import(specifier, options)` for script-mode code.
pub fn host_import_dynamic(
    vm: &mut Vm,
    spec: Value,
    referrer: Option<&str>,
    opts: Value,
) -> Result<ObjectId, JsError> {
    let promise_atom = vm.atoms.intern("Promise");
    let saved_promise = vm.global_binding(promise_atom);
    if let Some(original) = ORIGINAL_PROMISE.with(|slot| slot.get()) {
        vm.declare_global(promise_atom, original, true);
    }
    let capability = promise_capability(vm);
    if let Some(binding) = saved_promise {
        vm.declare_global(promise_atom, binding.value, binding.defined);
    }
    let (promise, resolve, reject) = capability?;
    let promise_id = match promise.as_object() {
        Some(id) => id,
        None => {
            unroot_three(vm, promise, resolve, reject);
            return Err(JsError::new(
                ErrorKind::InternalError,
                "import() did not return an object",
            ));
        }
    };
    match import_request(vm, &mut RealmHost, spec, opts) {
        Ok((specifier, module_type)) => {
            let referrer = referrer
                .map(str::to_owned)
                .or_else(|| {
                    ENTRY_URL.with(|url| {
                        let url = url.borrow().clone();
                        (!url.is_empty()).then_some(url)
                    })
                })
                .unwrap_or_default();
            IMPORT_QUEUE.with(|queue| {
                queue.borrow_mut().push_back(QueuedImport {
                    referrer,
                    specifier,
                    module_type,
                    promise,
                    resolve,
                    reject,
                })
            });
            Ok(promise_id)
        }
        Err(error) => {
            let _ = reject_capability(vm, &mut RealmHost, reject, &error);
            unroot_three(vm, promise, resolve, reject);
            Ok(promise_id)
        }
    }
}

/// Starts the entry module of the current session.
pub fn start_module_entry(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    let Some(mut session) = MODULE_SESSION.with(|cell| cell.borrow_mut().take()) else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "module session is not active",
        ));
    };
    let entry_url = session.loader.entry_url.clone();
    let result =
        session
            .runtime
            .start_import(vm, Some(host), &mut session.loader, &entry_url, None);
    if let Ok(id) = &result {
        session.entry = Some(EntryState {
            id: *id,
            outcome: None,
            waiting: Vec::new(),
        });
    }
    MODULE_SESSION.with(|cell| *cell.borrow_mut() = Some(session));
    result.map(|_| ())
}

/// Takes the entry module's settled outcome if one is ready.
pub fn take_entry_outcome() -> Option<Result<Value, JsError>> {
    MODULE_SESSION.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .and_then(|session| session.entry.as_mut())
            .and_then(|entry| entry.outcome.take())
    })
}

/// Drains microtasks, starts queued dynamic imports and polls pending modules.
pub fn run_jobs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    let Some(mut session) = MODULE_SESSION.with(|cell| cell.borrow_mut().take()) else {
        return Ok(());
    };
    let outcome = (|| -> Result<(), JsError> {
        loop {
            let mut progressed = drain_microtasks(vm, host, MICROTASK_STEPS)? > 0;
            while let Some(item) = IMPORT_QUEUE.with(|queue| queue.borrow_mut().pop_front()) {
                progressed = true;
                let resolved = session.loader.resolve_specifier(
                    &item.specifier,
                    Some(&item.referrer),
                    item.module_type.as_deref(),
                );
                let started = match resolved {
                    Ok(url) => session.runtime.start_import(
                        vm,
                        Some(&mut *host),
                        &mut session.loader,
                        &url,
                        item.module_type.as_deref(),
                    ),
                    Err(error) => Err(error),
                };
                match started {
                    Ok(id) => session.active.push(ActiveImport {
                        id,
                        promise: item.promise,
                        resolve: item.resolve,
                        reject: item.reject,
                        waiting: Vec::new(),
                    }),
                    Err(error) => {
                        reject_capability(vm, host, item.reject, &error)?;
                        unroot_three(vm, item.promise, item.resolve, item.reject);
                    }
                }
            }
            let mut index = 0;
            while index < session.active.len() {
                let id = session.active[index].id;
                let previous = session.active[index].waiting.clone();
                match session
                    .runtime
                    .poll_import(vm, Some(&mut *host), &mut session.loader, id)
                {
                    Ok(ImportProgress::Done(namespace)) => {
                        let item = session.active.remove(index);
                        let _ =
                            vm.call_value(item.resolve, Value::UNDEFINED, &[namespace], host)?;
                        unroot_three(vm, item.promise, item.resolve, item.reject);
                        progressed = true;
                    }
                    Err(error) => {
                        let item = session.active.remove(index);
                        reject_capability(vm, host, item.reject, &error)?;
                        unroot_three(vm, item.promise, item.resolve, item.reject);
                        progressed = true;
                    }
                    Ok(ImportProgress::Waiting(promises)) => {
                        if !same_values(&previous, &promises) {
                            progressed = true;
                        }
                        session.active[index].waiting = promises;
                        index += 1;
                    }
                }
            }
            let entry = session
                .entry
                .as_ref()
                .filter(|entry| entry.outcome.is_none())
                .map(|entry| (entry.id, entry.waiting.clone()));
            if let Some((id, previous)) = entry {
                match session
                    .runtime
                    .poll_import(vm, Some(&mut *host), &mut session.loader, id)
                {
                    Ok(ImportProgress::Done(namespace)) => {
                        if let Some(entry) = session.entry.as_mut() {
                            entry.outcome = Some(Ok(namespace));
                        }
                        progressed = true;
                    }
                    Err(error) => {
                        if let Some(entry) = session.entry.as_mut() {
                            entry.outcome = Some(Err(error));
                        }
                        progressed = true;
                    }
                    Ok(ImportProgress::Waiting(promises)) => {
                        if !same_values(&previous, &promises) {
                            progressed = true;
                        }
                        if let Some(entry) = session.entry.as_mut() {
                            entry.waiting = promises;
                        }
                    }
                }
            }
            if !progressed {
                return Ok(());
            }
        }
    })();
    MODULE_SESSION.with(|cell| *cell.borrow_mut() = Some(session));
    outcome
}
