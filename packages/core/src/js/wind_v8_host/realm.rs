// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Realm handles, parked-VM borrowing, and shared Wind evaluation helpers.

use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::JsValue;
use wind::DefaultHost;
use wind::error::JsError;
use wind::host::HostHandle;
use wind::realm::{Realm, RealmSnapshot};
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use super::backend::V8Host;
use super::convert::{v8_to_wind, wind_to_v8, with_bridge_host};
use super::handles::{SharedRef, VmLease, VmSwap, return_parked_vm};
use super::runtime::RuntimeError;
use crate::js::wind_bridge::WindBridgeHost;
use crate::js::wind_wasm_exports::by_value_envelope;

const MICROTASK_STEPS: usize = 4096;
const LAZY_MIN_BYTES: u32 = 256;

pub(crate) struct V8Realm {
    pub host: WindBridgeHost<V8Host>,
    pub shared: SharedRef,
}

#[derive(Clone)]
pub(crate) struct RealmHandle {
    pub shared: SharedRef,
    pub inner: Rc<RefCell<V8Realm>>,
}

thread_local! {
    static PREPARED: RefCell<Option<Realm>> = const { RefCell::new(None) };
}

/// Builds a page realm and keeps it in linear memory, without calling out of the module.
pub(crate) fn prepare_realm() -> Result<(), JsError> {
    PREPARED.set(Some(new_page_realm()?));
    Ok(())
}

fn new_page_realm() -> Result<Realm, JsError> {
    let mut realm = Realm::new_unshared()?;
    configure_window(&mut realm.vm)?;
    Ok(realm)
}

/// The part of a window's setup that asks nothing of its page.
fn configure_window(vm: &mut Vm) -> Result<(), JsError> {
    // Workers run in V8, so this is always a window, and browsers refuse to block those. Libraries
    // that catch the error then wait in another way.
    vm.can_block = false;
    // The global inherits these from the platform. It is an ordinary object, and deleting from
    // one of those never asks the host.
    let global = Value::from_object(global_of(vm));
    for name in ["console", "queueMicrotask"] {
        let atom = vm.atoms.intern(name);
        wind::vm::delete_property(vm, &mut DefaultHost, global, atom)?;
        vm.remove_binding(atom);
    }
    vm.enable_lazy_compilation(LAZY_MIN_BYTES);
    Ok(())
}

fn global_of(vm: &Vm) -> ObjectId {
    vm.global_object
        .expect("the bootstrap realm installs a global")
}

/// Builds a page or frame realm and parks its Vm for V8 callbacks.
pub(crate) fn build_realm(frame: Option<JsValue>) -> Result<RealmHandle, RuntimeError> {
    let is_frame = frame.is_some();
    // Avoid pinning a permanent second static VM copy for single-page isolates.
    let realm = if is_frame {
        RealmSnapshot::shared().and_then(|snapshot| {
            let mut realm = snapshot.instantiate();
            configure_window(&mut realm.vm)?;
            Ok(realm)
        })
    } else {
        PREPARED.take().map_or_else(new_page_realm, Ok)
    };
    let mut realm = realm.map_err(|error| RuntimeError::from_js(&error, None, None))?;
    // Kick interpreter tier-up here because top-level pages pop PREPARED from the
    // build-time realm image without calling RealmSnapshot::build_with.
    realm.vm.prime_interpreter();
    let backend = V8Host::new(frame.unwrap_or_else(|| js_sys::global().into()));
    let shared = backend.shared().clone();
    let mut host = WindBridgeHost::new(backend);
    let handle = shared.borrow().global_handle;
    let vm = &mut realm.vm;
    let global = global_of(vm);
    // Install Intl as an own global before allocating and attaching the window proxy prototype,
    // so define_on_window never forwards it onto V8's window proxy and platform stays rooted.
    super::locale::install(vm, &mut host, &shared, global)
        .map_err(|error| RuntimeError::from_js(&error, None, None))?;
    // Host APIs must be inherited, not own properties: polyfills inspect the descriptor
    // before shadowing a platform method, and must not replace the platform's copy.
    let platform = vm
        .alloc_host_object(HostHandle::new(handle), false)
        .as_object()
        .expect("a host wrapper is an object");
    shared.borrow_mut().wind_objs.insert(handle, platform);
    let mut header = vm.heap.header(global);
    header.proto = Some(platform);
    vm.heap.set_header(global, &header);
    if is_frame {
        let value = Value::from_object(global);
        for name in ["window", "self"] {
            let atom = vm.atoms.intern(name);
            wind::vm::set_property(vm, &mut host, value, atom, value, true)
                .map_err(|error| RuntimeError::from_js(&error, None, None))?;
        }
    }
    vm.pin_bootstrap_atoms();
    return_parked_vm(realm.vm, &shared);
    let inner = V8Realm {
        host,
        shared: shared.clone(),
    };
    Ok(RealmHandle {
        shared,
        inner: Rc::new(RefCell::new(inner)),
    })
}

/// Runs `run` on a realm's Vm and host, using a fresh host on reentry.
pub(crate) fn with_realm<T>(
    handle: &RealmHandle,
    run: impl FnOnce(&mut Vm, &mut WindBridgeHost<V8Host>, &SharedRef) -> Result<T, RuntimeError>,
) -> Result<T, RuntimeError> {
    if let Ok(mut realm) = handle.inner.try_borrow_mut() {
        let V8Realm { host, shared } = &mut *realm;
        let mut lease = VmLease::take(shared).ok_or_else(RuntimeError::busy)?;
        let _ = host.v8_entry(lease.vm());
        let result = run(lease.vm(), host, shared);
        let _ = host.v8_exit(lease.vm());
        if result.is_ok() {
            shared.borrow_mut().clear_v8_errors();
        }
        return result;
    }
    let shared = handle.shared.clone();
    let mut lease = VmLease::take(&shared).ok_or_else(RuntimeError::busy)?;
    let result = with_bridge_host(&shared, lease.vm(), |vm, host| {
        let _ = host.v8_entry(vm);
        run(vm, host, &shared)
    });
    if result.is_ok() {
        shared.borrow_mut().clear_v8_errors();
    }
    result
}

/// Compiles and runs `source` in `vm`.
pub(crate) fn eval_source_in(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    source: &str,
    is_module: bool,
) -> Result<Value, JsError> {
    eval_source_in_named(vm, host, source, is_module, None)
}

/// Compiles and runs `source` in `vm` with an optional script `url`.
pub(crate) fn eval_source_in_named(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    source: &str,
    is_module: bool,
    url: Option<&str>,
) -> Result<Value, JsError> {
    let value = eval_direct(vm, host, source, is_module, url)?;
    drain_in(vm, host, value)?;
    Ok(value)
}

fn eval_direct(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    source: &str,
    is_module: bool,
    url: Option<&str>,
) -> Result<Value, JsError> {
    if !is_module {
        return vm.eval_source_named(host, source, url);
    }
    let first_chunk = vm.chunks.mark();
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let program = wind::parser::parse_module_with_proposals(source, &mut vm.atoms, vm.proposals)?;
    let chunk =
        wind::compiler::compile_module(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks)?;
    if let Some(name) = url {
        vm.chunks.set_source_url(first_chunk, name);
    }
    vm.attach_source(first_chunk, source);
    vm.execute_chunk(chunk, this, &[], host)
}

pub(crate) fn drain_in(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    result: Value,
) -> Result<usize, JsError> {
    wind::finish_job(vm, host, result, MICROTASK_STEPS)
}

pub(crate) fn convert_out(vm: &mut Vm, shared: &SharedRef, value: Value) -> JsValue {
    wind_to_v8(vm, shared, value)
}

pub(crate) fn convert_in(vm: &mut Vm, shared: &SharedRef, value: &JsValue) -> Value {
    v8_to_wind(vm, shared, value)
}

/// Converts a Wind value into a CDP result, stringifying when `by_value`.
pub(crate) fn marshal_in(
    vm: &mut Vm,
    shared: &SharedRef,
    value: Value,
    by_value: bool,
) -> Result<JsValue, RuntimeError> {
    let v8 = convert_out(vm, shared, value);
    if !by_value {
        return Ok(v8);
    }
    let json = {
        let _swap = VmSwap::enter_unchecked(vm, shared.clone());
        js_sys::JSON::stringify(&v8)
    };
    let Ok(json) = json else {
        return Ok(JsValue::from_str(r#"{"k":"obj"}"#));
    };
    let text = JsValue::from(json).as_string();
    Ok(JsValue::from_str(&by_value_envelope(text.as_deref())))
}
