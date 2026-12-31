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
use super::classes::LANGUAGE_CTORS;
use super::convert::{check_crossing, v8_to_wind, wind_to_v8, with_bridge_host};
use super::ffi_guard;
use super::handles::{SharedRef, VmLease, VmSwap, WindRealmIntrinsics, return_parked_vm};
use super::runtime::RuntimeError;
use crate::js::wind_bridge::WindBridgeHost;
use crate::js::wind_wasm_exports::by_value_envelope;

const MICROTASK_STEPS: usize = 4096;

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

#[wasm_bindgen::prelude::wasm_bindgen]
pub fn ks_bridge_enter_reaction() {
    super::handles::enter_reaction();
}

#[wasm_bindgen::prelude::wasm_bindgen]
pub fn ks_bridge_exit_reaction() {
    super::handles::leave_reaction();
}

/// Builds a page realm and keeps it in linear memory, without calling out of the module.
pub(crate) fn prepare_realm() -> Result<(), JsError> {
    let mut realm = Realm::new_for_preinit()?;
    configure_window(&mut realm.vm)?;
    PREPARED.set(Some(realm));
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
    vm.enable_lazy_compilation(Vm::DEFAULT_LAZY_MIN_BYTES);
    Ok(())
}

fn global_of(vm: &Vm) -> ObjectId {
    vm.global_object
        .expect("the bootstrap realm installs a global")
}

fn binding_obj(vm: &mut Vm, name: &str) -> Option<ObjectId> {
    let atom = vm.atoms.intern(name);
    vm.global_value_of(atom)?.as_object()
}

fn prop_obj(vm: &mut Vm, obj: Option<ObjectId>, name: &str) -> Option<ObjectId> {
    let target = Value::from_object(obj?);
    let atom = vm.atoms.intern(name);
    wind::vm::get_property(vm, &mut DefaultHost, target, atom)
        .ok()?
        .as_object()
}

fn capture_wind_realm_intrinsics(vm: &mut Vm, shared: &SharedRef) {
    let async_fn_proto = binding_obj(vm, "__ks_async_func_proto");
    let gen_fn_proto = binding_obj(vm, "__ks_generator_func_proto");
    let async_gen_fn_proto = binding_obj(vm, "__ks_async_gen_func_proto");
    let proxy_ctor = binding_obj(vm, "Proxy");
    let language_ctors = std::array::from_fn(|index| binding_obj(vm, LANGUAGE_CTORS[index]));
    let intrinsics = WindRealmIntrinsics {
        language_ctors,
        function_ctor: binding_obj(vm, "Function"),
        eval_fn: binding_obj(vm, "eval"),
        reflect_obj: binding_obj(vm, "Reflect"),
        proxy_ctor,
        proxy_revocable: prop_obj(vm, proxy_ctor, "revocable"),
        async_fn_ctor: prop_obj(vm, async_fn_proto, "constructor"),
        async_fn_proto,
        gen_fn_ctor: prop_obj(vm, gen_fn_proto, "constructor"),
        gen_fn_proto,
        async_gen_fn_ctor: prop_obj(vm, async_gen_fn_proto, "constructor"),
        async_gen_fn_proto,
    };
    let mut pinned = vec![
        intrinsics.function_ctor,
        intrinsics.eval_fn,
        intrinsics.reflect_obj,
        intrinsics.proxy_ctor,
        intrinsics.proxy_revocable,
        intrinsics.async_fn_ctor,
        intrinsics.gen_fn_ctor,
        intrinsics.async_gen_fn_ctor,
    ];
    pinned.extend(intrinsics.language_ctors);
    let holder = vm.alloc_plain_object(wind::heap::SlabClass::Class0, wind::value::ShapeId::EMPTY);
    let _ = vm.host_roots.add(holder);
    for (index, id) in pinned.into_iter().enumerate() {
        if let Some(id) = id {
            let desc = wind::host::PropDesc::data(Value::from_object(id), true, true, true);
            let _ = wind::vm::define_own_property(
                vm,
                &mut DefaultHost,
                holder,
                Value::from_u32(index as u32),
                &desc,
            );
        }
    }
    shared.borrow_mut().wind_intrinsics = intrinsics;
}

fn install_readonly_import_globals(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    shared: &SharedRef,
    global: ObjectId,
) -> Result<(), JsError> {
    let hooks = [
        ("__ks_import", crate::js::internals::dynamic_import_hook()),
        (
            "__ks_resolve_import_map",
            crate::js::internals::resolve_import_map_hook(),
        ),
    ];
    for (name, hook) in hooks {
        let Some(func) = hook else { continue };
        let mut scope = super::roots::VmRootScope::enter(vm);
        let value = v8_to_wind(scope.vm(), shared, func.as_ref());
        scope.root(value);
        let key = v8_to_wind(scope.vm(), shared, &JsValue::from_str(name));
        scope.root(key);
        let desc = wind::host::PropDesc::data(value, false, false, false);
        let _ = wind::vm::define_own_property(
            scope.vm(),
            host,
            Value::from_object(global),
            key,
            &desc,
        )?;
    }
    Ok(())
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
    // Rebuilds PREPARED's atom table under the runtime instance seed.
    realm.rekey();
    // Kick interpreter tier-up here because top-level pages pop PREPARED from the
    // build-time realm image without calling RealmSnapshot::build_with.
    realm.vm.prime_interpreter();
    let backend = V8Host::new_for_realm(frame.unwrap_or_else(|| js_sys::global().into()), is_frame);
    let shared = backend.shared().clone();
    let mut host = WindBridgeHost::new(backend);
    let handle = shared.borrow().global_handle;
    let vm = &mut realm.vm;
    let global = global_of(vm);
    // Install Intl as an own global before allocating and attaching the window proxy prototype,
    // so define_on_window never forwards it onto V8's window proxy and platform stays rooted.
    super::locale::install(vm, &mut host, &shared, global, is_frame)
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
    } else {
        install_readonly_import_globals(vm, &mut host, &shared, global)
            .map_err(|error| RuntimeError::from_js(&error, None, None))?;
    }
    capture_wind_realm_intrinsics(vm, &shared);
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

/// RAII guard pairing `WindBridgeHost::v8_entry` with `v8_exit` across unwinds (SEC-10-02).
struct V8EntryGuard<'a> {
    vm: &'a mut Vm,
    host: &'a mut WindBridgeHost<V8Host>,
}

impl<'a> V8EntryGuard<'a> {
    fn enter(vm: &'a mut Vm, host: &'a mut WindBridgeHost<V8Host>) -> Self {
        let _ = host.v8_entry(vm);
        Self { vm, host }
    }
}

impl Drop for V8EntryGuard<'_> {
    fn drop(&mut self) {
        let _ = self.host.v8_exit(self.vm);
    }
}

/// Runs `run` on a realm's Vm and host, using a fresh host on reentry.
pub(crate) fn with_realm<T>(
    handle: &RealmHandle,
    run: impl FnOnce(&mut Vm, &mut WindBridgeHost<V8Host>, &SharedRef) -> Result<T, RuntimeError>,
) -> Result<T, RuntimeError> {
    ffi_guard::ensure_realm_active(&handle.shared)?;
    if let Ok(mut realm) = handle.inner.try_borrow_mut() {
        let V8Realm { host, shared } = &mut *realm;
        let mut lease = VmLease::take(shared).ok_or_else(RuntimeError::busy)?;
        let result = {
            let guard = V8EntryGuard::enter(lease.vm(), host);
            run(guard.vm, guard.host, shared)
        };
        if result.is_ok() {
            if let Ok(mut state) = shared.try_borrow_mut() {
                state.clear_v8_errors();
            }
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
        if let Ok(mut state) = shared.try_borrow_mut() {
            state.clear_v8_errors();
        }
    }
    result
}

/// Compiles and runs owned classic script `source` in `vm`, dropping it before execution.
/// Drains microtasks afterwards so CDP and call entrypoints see settled synchronous work.
pub(crate) fn eval_source_in_owned(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    source: String,
    url: Option<&str>,
) -> Result<Value, JsError> {
    let value = vm.eval_source_named_owned(host, source, url)?;
    drain_in(vm, host, value)?;
    Ok(value)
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
    check_crossing(vm).map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
    if !by_value {
        return Ok(v8);
    }
    let json = {
        let Some(_swap) = VmSwap::enter(vm, shared.clone()) else {
            return Err(RuntimeError::from_js(
                &super::handles::crossing_error(),
                None,
                Some(shared),
            ));
        };
        js_sys::JSON::stringify(&v8)
    };
    let Ok(json) = json else {
        return Ok(JsValue::from_str(r#"{"k":"obj"}"#));
    };
    let text = JsValue::from(json).as_string();
    Ok(JsValue::from_str(&by_value_envelope(text.as_deref())))
}
