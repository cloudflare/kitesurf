// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bidirectional conversion between V8 values and Wind values, with Wind objects exposed to V8
//! through shared Proxy traps.

use js_sys::{Array, Object, Reflect};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wind::builtins::bigint_ops;
use wind::error::JsError;
use wind::host::{HostHandle, HostHooks, PropDesc};
use wind::value::{ObjectId, ShapeId, StringId, SymbolId, Value};
use wind::vm::{Vm, define_own_property, get_element, get_property, set_element};

use super::backend::V8Host;
use super::classes::{self, IntrinsicSlot};
use super::construct_result::result_to_v8;
use super::glue::{self, PrimordialMap, V8Kind, object_id};
use super::handles::{
    SharedRef, V8_ARRAY_METHODS, V8_ERROR_NAMES, wind_error_intrinsic, with_active_vm,
};
use super::ffi_guard;
use super::proxy_traps;
use super::roots::VmRootScope;
use crate::js::wind_bridge::{BridgeCaches, WindBridgeHost, security, strings};

#[path = "convert_helpers.rs"]
mod helpers;

use helpers::{attach_host_proto, shared_constructor};
pub(super) use helpers::{copy_plain_list, host_object_for_slot};

const MAX_DEPTH: u32 = 32;
const UTF16_CHUNK_UNITS: usize = 8192;

pub(super) fn with_active_host<T>(
    shared: &SharedRef,
    fallback: T,
    run: impl FnOnce(&mut Vm, &mut WindBridgeHost<V8Host>) -> T,
) -> T {
    super::buffers::after_v8_call(shared);
    with_active_vm(shared, fallback, |vm| with_nested_host(vm, shared, run))
}

const MAX_SPARE_CACHES: usize = 4;

struct BridgeHostGuard<'a> {
    shared: &'a SharedRef,
    vm: &'a mut Vm,
    host: Option<WindBridgeHost<V8Host>>,
}

impl Drop for BridgeHostGuard<'_> {
    fn drop(&mut self) {
        let Some(mut host) = self.host.take() else {
            return;
        };
        let exited = host.v8_exit(self.vm).is_ok();
        if exited && !std::thread::panicking() {
            let mut caches = host.into_boxed_caches();
            caches.clear_parked();
            if let Ok(mut state) = self.shared.try_borrow_mut() {
                if state.spare_caches.len() < MAX_SPARE_CACHES {
                    state.spare_caches.push(caches);
                }
            }
        }
    }
}

/// Runs `run` on a host built from a parked cache set, then parks the caches again.
pub(super) fn with_bridge_host<T>(
    shared: &SharedRef,
    vm: &mut Vm,
    run: impl FnOnce(&mut Vm, &mut WindBridgeHost<V8Host>) -> T,
) -> T {
    let caches = shared
        .try_borrow_mut()
        .ok()
        .and_then(|mut state| state.spare_caches.pop())
        .unwrap_or_else(|| Box::new(BridgeCaches::new()));
    let host = WindBridgeHost::with_boxed_caches(V8Host::from_shared(shared.clone()), caches, vm);
    let mut guard = BridgeHostGuard {
        shared,
        vm,
        host: Some(host),
    };
    let host_ref = guard.host.as_mut().expect("bridge host guard holds host");
    run(guard.vm, host_ref)
}

pub(super) fn with_nested_host<T>(
    vm: &mut Vm,
    shared: &SharedRef,
    run: impl FnOnce(&mut Vm, &mut WindBridgeHost<V8Host>) -> T,
) -> T {
    with_bridge_host(shared, vm, run)
}

pub(crate) fn global_value(vm: &mut Vm, name: &str) -> Option<Value> {
    let atom = vm.atoms.intern(name);
    vm.global_value_of(atom)
}

fn wind_intrinsic_to_v8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    id: ObjectId,
) -> Option<JsValue> {
    let (object_proto, array_proto, function_proto, error_proto) = {
        let state = shared.borrow();
        (
            state.v8_object_proto.clone(),
            state.v8_array_proto.clone(),
            state.v8_function_proto.clone(),
            state.v8_error_proto.clone(),
        )
    };
    if vm.intrinsics.object_proto == Some(id) {
        return Some(object_proto);
    }
    if vm.intrinsics.array_proto == Some(id) {
        return Some(array_proto);
    }
    if vm.intrinsics.function_proto == Some(id) {
        return Some(function_proto);
    }
    if vm.intrinsics.error_proto == Some(id) {
        return Some(error_proto);
    }
    for (index, name) in V8_ERROR_NAMES.iter().enumerate() {
        if wind_error_intrinsic(vm, name) == Some(id) {
            return Some(shared.borrow().v8_error_protos[index].clone());
        }
    }
    if vm.heap.kind_of(id) == wind::heap::ObjectKind::NativeFn {
        if let Some(ctor) = shared_constructor(vm, shared, Value::from_object(id)) {
            return Some(ctor);
        }
        if let Some(method) = proxy_traps::function_prototype_method(vm, host, shared, id) {
            return Some(method);
        }
        if let Some(ctor) = wind_language_ctor_to_v8(shared, id) {
            return Some(ctor);
        }
    }
    classes::wind_class_to_v8(vm, shared, id)
}

/// Maps a Wind realm's original language constructor back to V8's original, both captured at
/// realm boot, so a page replacement of either global cannot change the pair.
fn wind_language_ctor_to_v8(shared: &SharedRef, id: ObjectId) -> Option<JsValue> {
    let state = shared.borrow();
    let index = state
        .wind_intrinsics
        .language_ctors
        .iter()
        .position(|&known| known == Some(id))?;
    let value = state.v8_classes.language_value(index)?.clone();
    (value.is_object() || value.is_function()).then_some(value)
}

fn utf16_to_v8(units: &[u16]) -> JsValue {
    if units.len() <= UTF16_CHUNK_UNITS {
        return JsValue::from(js_sys::JsString::from_char_code(units));
    }
    let chunks: Vec<JsValue> = units
        .chunks(UTF16_CHUNK_UNITS)
        .map(|chunk| JsValue::from(js_sys::JsString::from_char_code(chunk)))
        .collect();
    let parts = glue::arg_array(&chunks);
    glue::join_strings(&parts).unwrap_or(JsValue::UNDEFINED)
}

/// The V8 string for the name of a property, which can have lone surrogates.
pub(super) fn name_to_v8(name: &str) -> JsValue {
    if wind::names::has_stand_in(name) {
        return utf16_to_v8(&wind::names::to_units(name));
    }
    JsValue::from_str(name)
}

pub(crate) fn wind_string_to_v8(vm: &mut Vm, id: StringId) -> JsValue {
    let units = vm.heap.string_len(id) as usize;
    if let Err(error) = security::check_string_units(vm, units) {
        security::record_string_error(vm, error);
        return JsValue::UNDEFINED;
    }
    if let Some(bytes) = vm.heap.string_latin1_bytes(id) {
        if bytes.is_ascii() {
            if let Ok(text) = core::str::from_utf8(bytes) {
                return JsValue::from_str(text);
            }
        }
        let units: Vec<u16> = bytes.iter().map(|&byte| u16::from(byte)).collect();
        return utf16_to_v8(&units);
    }
    let units = vm.heap.string_code_units(id);
    utf16_to_v8(&units)
}

fn well_known_symbol(raw: u32) -> Option<JsValue> {
    let symbol: JsValue = match raw {
        0 => js_sys::Symbol::iterator().into(),
        1 => js_sys::Symbol::async_iterator().into(),
        2 => js_sys::Symbol::to_string_tag().into(),
        3 => js_sys::Symbol::to_primitive().into(),
        4 => js_sys::Symbol::has_instance().into(),
        5 => js_sys::Symbol::is_concat_spreadable().into(),
        6 => js_sys::Symbol::species().into(),
        7 => js_sys::Symbol::match_().into(),
        8 => glue::match_all_symbol(),
        9 => js_sys::Symbol::replace().into(),
        10 => js_sys::Symbol::search().into(),
        11 => js_sys::Symbol::split().into(),
        12 => js_sys::Symbol::unscopables().into(),
        13 => js_sys::Symbol::dispose().into(),
        14 => js_sys::Symbol::async_dispose().into(),
        _ => return None,
    };
    Some(symbol)
}

/// Starts the map from V8 symbols to Wind's with the ones that both engines define.
pub(super) fn well_known_symbol_ids() -> PrimordialMap {
    let ids = PrimordialMap::new();
    for raw in 0..15u32 {
        if let Some(symbol) = well_known_symbol(raw) {
            ids.set(&symbol, &JsValue::from_f64(f64::from(raw)));
        }
    }
    ids
}

fn wind_symbol_to_v8(vm: &mut Vm, shared: &SharedRef, id: SymbolId) -> JsValue {
    if let Some(symbol) = well_known_symbol(id.0) {
        return symbol;
    }
    if let Some(key) = wind::builtins::symbol::key_for_symbol(vm, id) {
        return js_sys::Symbol::for_(&key).into();
    }
    let existing = shared.borrow().wind_sym_to_v8.get(&id.0).cloned();
    if let Some(existing) = existing {
        return existing;
    }
    let description = vm
        .heap
        .symbol(id)
        .and_then(|data| data.description)
        .map_or(JsValue::UNDEFINED, |text| wind_string_to_v8(vm, text));
    if vm.is_terminated() || vm.pending_error.is_some() {
        return JsValue::UNDEFINED;
    }
    let symbol = glue::new_symbol(&description);
    vm.heap.pin_symbol(id);
    let mut state = shared.borrow_mut();
    state.wind_sym_to_v8.insert(id.0, symbol.clone());
    state
        .v8_sym_to_wind
        .set(&symbol, &JsValue::from_f64(f64::from(id.0)));
    symbol
}

fn v8_symbol_to_wind(vm: &mut Vm, shared: &SharedRef, value: &JsValue) -> Value {
    let existing = shared.borrow().v8_sym_to_wind.get(value).as_f64();
    if let Some(raw) = existing {
        return Value::from_symbol(SymbolId(raw as u32));
    }
    if let Ok(sym) = value.clone().dyn_into::<js_sys::Symbol>() {
        if let Some(key) = js_sys::Symbol::key_for(&sym).as_string() {
            let id = wind::builtins::symbol::symbol_for_key(vm, &key);
            return Value::from_symbol(id);
        }
    }
    let description = glue::symbol_description(value);
    let id = if description.is_undefined() {
        vm.heap.alloc_symbol(None, false)
    } else {
        let description = v8_string_to_wind(vm, &description);
        vm.with_rooted([description], |vm| {
            vm.heap.alloc_symbol(description.as_string(), false)
        })
    };
    vm.heap.pin_symbol(id);
    let mut state = shared.borrow_mut();
    state
        .v8_sym_to_wind
        .set(value, &JsValue::from_f64(f64::from(id.0)));
    state.wind_sym_to_v8.insert(id.0, value.clone());
    Value::from_symbol(id)
}

fn wind_bigint_to_v8(vm: &Vm, id: wind::value::BigIntId) -> JsValue {
    let Some(big) = vm.heap.bigint(id) else {
        return JsValue::UNDEFINED;
    };
    let Ok(text) = bigint_ops::to_string_radix(big, 10) else {
        return JsValue::UNDEFINED;
    };
    js_sys::BigInt::new(&JsValue::from_str(&text))
        .map(Into::into)
        .unwrap_or(JsValue::UNDEFINED)
}

fn v8_bigint_to_wind(vm: &mut Vm, value: &JsValue) -> Value {
    let big: js_sys::BigInt = value.clone().unchecked_into();
    let text = match bigint_ops_text(&big) {
        Some(text) => text,
        None => return Value::UNDEFINED,
    };
    let Some(parsed) = bigint_ops::from_str_ecma(&text) else {
        return Value::UNDEFINED;
    };
    let id = vm.heap.alloc_bigint(parsed);
    Value::from_bigint(id)
}

fn bigint_ops_text(big: &js_sys::BigInt) -> Option<String> {
    let js = js_sys::BigInt::to_string(big, 10).ok()?;
    Some(String::from(&js))
}

pub(crate) fn host_object_value(
    vm: &mut Vm,
    shared: &SharedRef,
    value: &JsValue,
    callable: bool,
) -> Value {
    let raw = shared.borrow_mut().intern(value);
    let cached = shared.borrow().wind_objs.get(&raw).copied();
    if let Some(id) = cached {
        if vm.heap.is_live(id) {
            let header = vm.heap.header(id);
            if header.kind == wind::heap::ObjectKind::Host && header.host_handle().raw() == raw {
                if !callable && header.proto.is_none() {
                    let mut scope = VmRootScope::enter(vm);
                    let rooted = scope.root_object(id);
                    attach_host_proto(scope.vm(), shared, value, rooted, raw);
                }
                return Value::from_object(id);
            }
        }
    }
    let wrapper = vm.alloc_host_object(HostHandle::new(raw), callable);
    if let Some(id) = wrapper.as_object() {
        let mut scope = VmRootScope::enter(vm);
        let rooted = scope.root_object(id);
        if !callable {
            attach_host_proto(scope.vm(), shared, value, rooted, raw);
        }
        let vm = scope.vm();
        if vm.heap.is_live(id) {
            let header = vm.heap.header(id);
            if header.kind == wind::heap::ObjectKind::Host && header.host_handle().raw() == raw {
                shared.borrow_mut().wind_objs.insert(raw, id);
            }
        }
    }
    wrapper
}

pub(super) fn v8_intrinsic_proto(
    vm: &mut Vm,
    shared: &SharedRef,
    value: &JsValue,
) -> Option<Value> {
    let position = shared.borrow().intrinsic_position(value)?;
    intrinsic_to_wind(vm, None, shared, position)
}

fn live_object(vm: &Vm, id: Option<ObjectId>) -> Option<Value> {
    let id = id?;
    vm.heap.is_live(id).then(|| Value::from_object(id))
}

/// Translates the V8 intrinsic at `position` using the declarative `IntrinsicSlot` table.
fn intrinsic_to_wind(
    vm: &mut Vm,
    host: Option<&mut dyn HostHooks<Vm>>,
    shared: &SharedRef,
    position: u32,
) -> Option<Value> {
    let (slot, wind_ids) = {
        let state = shared.borrow();
        (
            state.v8_classes.intrinsic_slot(position),
            state.wind_intrinsics,
        )
    };
    let Some(slot) = slot else {
        let index = shared.borrow().v8_classes.language_index(position);
        return match index {
            Some(index) => live_object(vm, wind_ids.language_ctors.get(index).copied().flatten()),
            None => classes::class_at(vm, position),
        };
    };
    let proto = match slot {
        IntrinsicSlot::ObjectProto => vm.intrinsics.object_proto,
        IntrinsicSlot::ArrayProto => vm.intrinsics.array_proto,
        IntrinsicSlot::FunctionProto => vm.intrinsics.function_proto,
        IntrinsicSlot::ErrorProto => vm.intrinsics.error_proto,
        IntrinsicSlot::TypeErrorProto => wind_error_intrinsic(vm, V8_ERROR_NAMES[0]),
        IntrinsicSlot::RangeErrorProto => wind_error_intrinsic(vm, V8_ERROR_NAMES[1]),
        IntrinsicSlot::ReferenceErrorProto => wind_error_intrinsic(vm, V8_ERROR_NAMES[2]),
        IntrinsicSlot::SyntaxErrorProto => wind_error_intrinsic(vm, V8_ERROR_NAMES[3]),
        IntrinsicSlot::EvalErrorProto => wind_error_intrinsic(vm, V8_ERROR_NAMES[4]),
        IntrinsicSlot::UriErrorProto => wind_error_intrinsic(vm, V8_ERROR_NAMES[5]),
        IntrinsicSlot::TypeErrorCtor => return global_value(vm, V8_ERROR_NAMES[0]),
        IntrinsicSlot::RangeErrorCtor => return global_value(vm, V8_ERROR_NAMES[1]),
        IntrinsicSlot::ReferenceErrorCtor => return global_value(vm, V8_ERROR_NAMES[2]),
        IntrinsicSlot::SyntaxErrorCtor => return global_value(vm, V8_ERROR_NAMES[3]),
        IntrinsicSlot::EvalErrorCtor => return global_value(vm, V8_ERROR_NAMES[4]),
        IntrinsicSlot::UriErrorCtor => return global_value(vm, V8_ERROR_NAMES[5]),
        IntrinsicSlot::FunctionCtor | IntrinsicSlot::FunctionShim => {
            return live_object(vm, wind_ids.function_ctor)
                .or_else(|| global_value(vm, "Function"));
        }
        IntrinsicSlot::ObjectCtor => return global_value(vm, "Object"),
        IntrinsicSlot::ArrayCtor => return global_value(vm, "Array"),
        IntrinsicSlot::ErrorCtor => return global_value(vm, "Error"),
        IntrinsicSlot::JsonObj => return global_value(vm, "JSON"),
        IntrinsicSlot::MathObj => return global_value(vm, "Math"),
        IntrinsicSlot::ReflectObj => {
            return live_object(vm, wind_ids.reflect_obj).or_else(|| global_value(vm, "Reflect"));
        }
        IntrinsicSlot::ProxyCtor => {
            return live_object(vm, wind_ids.proxy_ctor).or_else(|| global_value(vm, "Proxy"));
        }
        IntrinsicSlot::ProxyRevocable => return live_object(vm, wind_ids.proxy_revocable),
        IntrinsicSlot::AsyncFunctionCtor => return live_object(vm, wind_ids.async_fn_ctor),
        IntrinsicSlot::AsyncFunctionProto => return live_object(vm, wind_ids.async_fn_proto),
        IntrinsicSlot::GeneratorFunctionCtor => return live_object(vm, wind_ids.gen_fn_ctor),
        IntrinsicSlot::GeneratorFunctionProto => return live_object(vm, wind_ids.gen_fn_proto),
        IntrinsicSlot::AsyncGeneratorFunctionCtor => {
            return live_object(vm, wind_ids.async_gen_fn_ctor);
        }
        IntrinsicSlot::AsyncGeneratorFunctionProto => {
            return live_object(vm, wind_ids.async_gen_fn_proto);
        }
        IntrinsicSlot::EvalFn => {
            return live_object(vm, wind_ids.eval_fn).or_else(|| global_value(vm, "eval"));
        }
        // The page-script eval shim is a page-visible wrapper: wrap it as a host function so
        // window.eval keeps its ks_eval_page path instead of running Wind's own eval.
        IntrinsicSlot::EvalShim => return None,
        IntrinsicSlot::ArrayEntries
        | IntrinsicSlot::ArrayKeys
        | IntrinsicSlot::ArrayValues
        | IntrinsicSlot::ArrayForEach => {
            let offset = slot as usize - IntrinsicSlot::ArrayEntries as usize;
            let method = vm.atoms.intern(V8_ARRAY_METHODS.get(offset)?);
            let proto = Value::from_object(vm.intrinsics.array_proto?);
            return match host {
                Some(host) => get_property(vm, host, proto, method).ok(),
                None => with_nested_host(vm, shared, |vm, host| {
                    get_property(vm, host, proto, method).ok()
                }),
            };
        }
    };
    proto.map(Value::from_object)
}

/// Returns the wrapper of a page object that crossed before.
fn known_host_object(vm: &Vm, shared: &SharedRef, raw: u32) -> Option<Value> {
    let state = shared.borrow();
    if !state.has_live_handle(raw) {
        return None;
    }
    let id = state.wind_objs.get(&raw).copied()?;
    if !vm.heap.is_live(id) {
        return None;
    }
    let header = vm.heap.header(id);
    let known = header.kind == wind::heap::ObjectKind::Host
        && header.host_handle().raw() == raw
        && (header.proto.is_some() || header.flags & wind::heap::FLAG_CALLABLE != 0);
    known.then(|| Value::from_object(id))
}

fn v8_string_to_wind(vm: &mut Vm, value: &JsValue) -> Value {
    let js: &js_sys::JsString = value.unchecked_ref();
    let text = value.as_string().unwrap_or_default();
    // UTF-8 never has fewer bytes than UTF-16 has units, so only huge texts ask V8 for the length.
    if text.len() > vm.heap.string_max_units() as usize {
        if let Err(error) = security::check_string_units(vm, js.length() as usize) {
            security::record_string_error(vm, error);
            return Value::UNDEFINED;
        }
    }
    // UTF-8 cannot hold half of a surrogate pair, so the copy has this character instead.
    if text.contains('\u{fffd}') {
        let units: Vec<u16> = js.iter().collect();
        return Value::from_string(strings::intern_units(vm, &units, &mut Vec::new()));
    }
    Value::from_string(strings::intern_string(vm, text))
}

pub(crate) fn v8_to_wind(vm: &mut Vm, shared: &SharedRef, value: &JsValue) -> Value {
    let kind = shared.borrow().classify(value);
    v8_kind_to_wind(vm, shared, value, kind)
}

pub(super) fn v8_kind_to_wind(
    vm: &mut Vm,
    shared: &SharedRef,
    value: &JsValue,
    kind: V8Kind,
) -> Value {
    super::handles::drain_pending_proxy_drops(vm, shared);
    let _guard = super::buffers::BinaryCrossing::enter(shared, false);
    classified_to_wind(vm, None, shared, value, kind)
}

pub(super) fn v8_to_wind_in(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: &JsValue,
    _depth: u32,
) -> Value {
    let kind = shared.borrow().classify(value);
    classified_to_wind(vm, Some(host), shared, value, kind)
}

fn classified_to_wind(
    vm: &mut Vm,
    mut host: Option<&mut dyn HostHooks<Vm>>,
    shared: &SharedRef,
    value: &JsValue,
    kind: V8Kind,
) -> Value {
    let known = match kind {
        V8Kind::Undefined => return Value::UNDEFINED,
        V8Kind::Null => return Value::NULL,
        V8Kind::Bool(flag) => return if flag { Value::TRUE } else { Value::FALSE },
        V8Kind::Number => return Value::from_number(value.as_f64().unwrap_or(f64::NAN)),
        V8Kind::Text => return v8_string_to_wind(vm, value),
        V8Kind::Symbol => return v8_symbol_to_wind(vm, shared, value),
        V8Kind::BigInt => return v8_bigint_to_wind(vm, value),
        V8Kind::Proxy(id) => shared.borrow().proxy_value(id),
        V8Kind::Intrinsic(position) => match host.as_mut() {
            Some(host) => intrinsic_to_wind(vm, Some(&mut **host), shared, position),
            None => intrinsic_to_wind(vm, None, shared, position),
        },
        V8Kind::Handle(raw) => known_host_object(vm, shared, raw),
        V8Kind::Object | V8Kind::Function => None,
    };
    if let Some(known) = known {
        return known;
    }
    if matches!(kind, V8Kind::Function) || value.is_function() {
        return host_object_value(vm, shared, value, true);
    }
    if let Some(binary) = super::buffers::v8_binary_to_wind(vm, host, shared, value) {
        return binary;
    }
    host_object_value(vm, shared, value, false)
}

/// Returns the bridge error when an oversized crossing terminated `vm`.
pub(super) fn check_crossing(vm: &mut Vm) -> Result<(), JsError> {
    if let Some(error) = vm.take_pending_error() {
        return Err(error);
    }
    if vm.is_terminated() {
        return Err(security::string_length_error());
    }
    Ok(())
}

/// Returns `Err` when a trap's crossing stopped `vm`, as a V8 thrown value.
pub(super) fn trap_crossing(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
) -> Result<(), JsValue> {
    let Some(error) = check_crossing(vm).err() else {
        return Ok(());
    };
    result_to_v8(vm, host, shared, Err(error)).map(|_| ())
}

pub(crate) fn wind_to_v8(vm: &mut Vm, shared: &SharedRef, value: Value) -> JsValue {
    super::handles::drain_pending_proxy_drops(vm, shared);
    if let Some(converted) = wind_fast_to_v8(vm, shared, value) {
        return converted;
    }
    let _guard = super::buffers::BinaryCrossing::enter(shared, true);
    with_nested_host(vm, shared, |vm, host| {
        wind_to_v8_in(vm, host, shared, value, 0)
    })
}

// Converts primitives and host objects, which need no bridge host.
fn wind_fast_to_v8(vm: &mut Vm, shared: &SharedRef, value: Value) -> Option<JsValue> {
    if value.is_undefined() {
        return Some(JsValue::UNDEFINED);
    }
    if value.is_null() {
        return Some(JsValue::NULL);
    }
    if let Some(flag) = value.as_bool() {
        return Some(JsValue::from_bool(flag));
    }
    if let Some(number) = value.as_f64() {
        return Some(JsValue::from_f64(number));
    }
    if let Some(id) = value.as_string() {
        return Some(wind_string_to_v8(vm, id));
    }
    if let Some(id) = value.as_symbol() {
        return Some(wind_symbol_to_v8(vm, shared, id));
    }
    if let Some(id) = value.as_bigint() {
        return Some(wind_bigint_to_v8(vm, id));
    }
    let id = value.as_object()?;
    if !vm.heap.is_live(id) {
        return None;
    }
    let header = vm.heap.header(id);
    if header.kind != wind::heap::ObjectKind::Host {
        return None;
    }
    let raw = header.host_handle().raw();
    Some(shared.borrow().lookup(raw).unwrap_or(JsValue::UNDEFINED))
}

pub(super) fn wind_to_v8_in(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: Value,
    depth: u32,
) -> JsValue {
    if let Some(converted) = wind_fast_to_v8(vm, shared, value) {
        return converted;
    }
    let Some(id) = value.as_object() else {
        return JsValue::UNDEFINED;
    };
    if !vm.heap.is_live(id) {
        return JsValue::UNDEFINED;
    }
    let kind = vm.heap.header(id).kind;
    let bytes = matches!(
        kind,
        wind::heap::ObjectKind::ArrayBuffer | wind::heap::ObjectKind::TypedArray
    );
    if bytes && depth < MAX_DEPTH {
        if let Some(converted) = super::buffers::wind_binary_to_v8(vm, host, shared, id, kind) {
            return converted;
        }
    }
    if let Some(intrinsic) = wind_intrinsic_to_v8(vm, host, shared, id) {
        return intrinsic;
    }
    proxy_for_value(vm, host, shared, value, kind)
}

fn proxy_for_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: Value,
    kind: wind::heap::ObjectKind,
) -> JsValue {
    let mut scope = VmRootScope::enter(vm);
    scope.root(value);
    let bits = value.to_bits();
    let found = {
        let state = shared.borrow();
        state
            .proxy_by_value
            .get(&bits)
            .map(|slot| (slot.id, super::glue::deref(&slot.weak)))
    };
    match found {
        Some((id, Some(existing))) => {
            shared.borrow().touch_proxy(id);
            return existing;
        }
        Some((_, None)) => {
            shared.borrow_mut().proxy_by_value.remove(&bits);
        }
        None => {}
    }
    let handler = ensure_proxy_handler(shared);
    let callable = wind::vm::is_callable(scope.vm(), value);
    let target = if callable {
        proxy_traps::function_proxy_target()
    } else if kind == wind::heap::ObjectKind::Array {
        JsValue::from(Array::new())
    } else {
        JsValue::from(Object::new())
    };
    if matches!(
        kind,
        wind::heap::ObjectKind::Closure
            | wind::heap::ObjectKind::NativeFn
            | wind::heap::ObjectKind::BoundFn
    ) {
        proxy_traps::sync_function_shell_meta(scope.vm(), host, shared, &target, value);
    }
    if !target.is_object() && !target.is_function() {
        return JsValue::UNDEFINED;
    }
    let Ok(proxy_value) = glue::new_proxy(&target, &handler) else {
        return JsValue::UNDEFINED;
    };
    glue::mark_proxy(&proxy_value);
    let root = scope.vm().host_roots.add(value);
    let mut state = shared.borrow_mut();
    state.add_proxy(value, root, &target, &proxy_value);
    proxy_value
}

fn make_fallible_closure1<F>(shared: SharedRef, f: F) -> JsValue
where
    F: Fn(&SharedRef, JsValue) -> Result<JsValue, JsValue> + 'static,
{
    Closure::<dyn Fn(JsValue) -> Result<JsValue, JsValue>>::own_aborting(move |a| {
        ffi_guard::catch_ffi_result(Some(&shared), || f(&shared, a))
    })
    .into_js_value()
}

fn make_fallible_closure2<F>(shared: SharedRef, f: F) -> JsValue
where
    F: Fn(&SharedRef, JsValue, JsValue) -> Result<JsValue, JsValue> + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue) -> Result<JsValue, JsValue>>::own_aborting(move |a, b| {
        ffi_guard::catch_ffi_result(Some(&shared), || f(&shared, a, b))
    })
    .into_js_value()
}

fn make_fallible_closure3<F>(shared: SharedRef, f: F) -> JsValue
where
    F: Fn(&SharedRef, JsValue, JsValue, JsValue) -> Result<JsValue, JsValue> + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue, JsValue) -> Result<JsValue, JsValue>>::own_aborting(
        move |a, b, c| ffi_guard::catch_ffi_result(Some(&shared), || f(&shared, a, b, c)),
    )
    .into_js_value()
}

fn make_fallible_closure4<F>(shared: SharedRef, f: F) -> JsValue
where
    F: Fn(&SharedRef, JsValue, JsValue, JsValue, JsValue) -> Result<JsValue, JsValue> + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue, JsValue, JsValue) -> Result<JsValue, JsValue>>::own_aborting(
        move |a, b, c, d| ffi_guard::catch_ffi_result(Some(&shared), || f(&shared, a, b, c, d)),
    )
    .into_js_value()
}

pub(super) fn set_trap(handler: &Object, name: &str, trap: &JsValue) {
    let _ = glue::set_own_data(handler, &JsValue::from_str(name), trap);
}

fn ensure_proxy_handler(shared: &SharedRef) -> JsValue {
    if let Some(handler) = shared.borrow().proxy_handler.clone() {
        return handler;
    }
    let handler = glue::null_object();
    let s = shared.clone();
    // Plain integers, so that a read does not call back into JavaScript to unpack them.
    let read_fast =
        Closure::<dyn Fn(u32, u32) -> Result<JsValue, JsValue>>::own_aborting(move |id, n| {
            ffi_guard::catch_ffi_result(Some(&s), || proxy_get_named(&s, id, n))
        })
        .into_js_value();
    let read_slow = make_fallible_closure3(shared.clone(), |s, t, k, r| proxy_get(s, &t, &k, &r));
    let s = shared.clone();
    let describe =
        Closure::<dyn Fn(JsValue, JsValue, i32) -> Result<JsValue, JsValue>>::own_aborting(
            move |t: JsValue, k: JsValue, name| {
                ffi_guard::catch_ffi_result(Some(&s), || proxy_traps::proxy_gopd(&s, &t, &k, name))
            },
        )
        .into_js_value();
    let s = shared.clone();
    let remember_name =
        Closure::<dyn Fn(u32, JsValue) -> bool>::own_aborting(move |n, k: JsValue| {
            ffi_guard::catch_ffi_value(Some(&s), false, || remember(&s, n, &k))
        })
        .into_js_value();
    let (targets, proxies) = {
        let state = shared.borrow();
        (
            state.proxy_by_target.as_js().clone(),
            state.proxy_ids.as_js().clone(),
        )
    };
    let traps = super::glue::read_traps(
        &targets,
        &proxies,
        &read_fast,
        &read_slow,
        &describe,
        &remember_name,
    );
    let get = traps.get(0);
    let gopd = traps.get(1);
    let set = make_fallible_closure4(shared.clone(), |s, t, k, v, r| proxy_set(s, &t, &k, &v, &r));
    let has = make_fallible_closure2(shared.clone(), |s, t, k| proxy_traps::proxy_has(s, &t, &k));
    let own_keys =
        make_fallible_closure1(shared.clone(), |s, t| proxy_traps::proxy_own_keys(s, &t));
    let define = make_fallible_closure3(shared.clone(), |s, t, k, d| {
        proxy_traps::proxy_define_property(s, &t, &k, &d)
    });
    let delete = make_fallible_closure2(shared.clone(), |s, t, k| {
        proxy_traps::proxy_delete_property(s, &t, &k)
    });
    let is_ext = make_fallible_closure1(shared.clone(), |s, t| {
        proxy_traps::proxy_is_extensible(s, &t)
    });
    let prev_ext = make_fallible_closure1(shared.clone(), |s, t| {
        proxy_traps::proxy_prevent_extensions(s, &t)
    });
    let get_proto = make_fallible_closure1(shared.clone(), |s, t| proxy_get_proto(s, &t));
    let set_proto = make_fallible_closure2(shared.clone(), |s, t, p| proxy_set_proto(s, &t, &p));
    let apply = make_fallible_closure3(shared.clone(), |s, t, this, args| {
        proxy_apply(s, &t, &this, &args)
    });
    let construct = make_fallible_closure3(shared.clone(), |s, t, args, new_target| {
        proxy_construct(s, &t, &args, &new_target)
    });
    set_trap(&handler, "get", &get);
    set_trap(&handler, "set", &set);
    set_trap(&handler, "has", &has);
    set_trap(&handler, "ownKeys", &own_keys);
    set_trap(&handler, "getOwnPropertyDescriptor", &gopd);
    set_trap(&handler, "defineProperty", &define);
    set_trap(&handler, "deleteProperty", &delete);
    set_trap(&handler, "isExtensible", &is_ext);
    set_trap(&handler, "preventExtensions", &prev_ext);
    set_trap(&handler, "getPrototypeOf", &get_proto);
    set_trap(&handler, "setPrototypeOf", &set_proto);
    set_trap(&handler, "apply", &apply);
    set_trap(&handler, "construct", &construct);
    let value: JsValue = handler.into();
    shared.borrow_mut().proxy_handler = Some(value.clone());
    value
}

pub(super) fn proxy_value_for_target(shared: &SharedRef, target: &JsValue) -> Option<Value> {
    let state = shared.borrow();
    state.proxy_value(object_id(&state.proxy_by_target, target)?)
}

pub(super) fn key_to_wind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    key: &JsValue,
) -> Value {
    v8_to_wind_in(vm, host, shared, key, 0)
}

/// Adds the property name `key` as number `n` of this realm. Number 0 starts a new list. The names
/// are the values of one rooted object that no script can reach. False means: read it by its text.
fn remember(shared: &SharedRef, n: u32, key: &JsValue) -> bool {
    with_active_host(shared, false, |vm, host| {
        if n == 0 {
            let old = {
                let mut state = shared.borrow_mut();
                std::mem::take(&mut state.read_names)
            };
            if let Some((_, root)) = old.holder {
                vm.host_roots.remove(root);
            }
            let holder = vm.alloc_plain_object(wind::heap::SlabClass::Class0, ShapeId::EMPTY);
            let root = vm.host_roots.add(holder);
            shared.borrow_mut().read_names.holder = Some((holder, root));
        }
        let (holder, len) = {
            let state = shared.borrow();
            match state.read_names.holder {
                Some((holder, _)) => (holder, state.read_names.names.len()),
                None => return false,
            }
        };
        if n as usize != len {
            return false;
        }
        let key_wind = v8_string_to_wind(vm, key);
        if vm.pending_error.is_some() || vm.is_terminated() {
            return false;
        }
        let desc = PropDesc::data(key_wind, true, true, true);
        let defined = vm.with_rooted([key_wind], |vm| {
            define_own_property(vm, host, holder, Value::from_u32(n), &desc)
        });
        if !matches!(defined, Ok(true)) {
            return false;
        }
        shared.borrow_mut().read_names.names.push(key_wind);
        true
    })
}

/// The `get` trap for a proxy that is its own receiver and a name that has a number.
fn proxy_get_named(shared: &SharedRef, id: u32, n: u32) -> Result<JsValue, JsValue> {
    let found = {
        let state = shared.borrow();
        (
            state.proxy_value(id),
            state.read_names.names.get(n as usize).copied(),
        )
    };
    let (Some(value), Some(key_wind)) = found else {
        return Ok(JsValue::UNDEFINED);
    };
    with_active_host(shared, Ok(JsValue::UNDEFINED), |vm, host| {
        let res = get_element(vm, host, value, key_wind);
        result_to_v8(vm, host, shared, res)
    })
}

fn v8_intrinsic_constructor(vm: &Vm, shared: &SharedRef, value: Value) -> Option<JsValue> {
    shared_constructor(vm, shared, value)
}

fn reflect_object_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    key_wind: Value,
    receiver_wind: Value,
) -> Result<Value, JsError> {
    let result = match wind::builtins::reflect::key_to_atom(vm, host, key_wind) {
        Ok(atom) => wind::builtins::reflect::object_get(vm, host, value, atom, receiver_wind),
        Err(error) => Err(error),
    };
    crate::js::wind_dom_fastpath::arm_v8_ran();
    result
}

fn reflect_object_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    key_wind: Value,
    val_wind: Value,
    receiver_wind: Value,
) -> Result<bool, JsError> {
    let result = match wind::builtins::reflect::key_to_atom(vm, host, key_wind) {
        Ok(atom) => {
            wind::builtins::reflect::object_set(vm, host, value, atom, val_wind, receiver_wind)
        }
        Err(error) => Err(error),
    };
    crate::js::wind_dom_fastpath::arm_v8_ran();
    result
}

fn proxy_get(
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
    receiver: &JsValue,
) -> Result<JsValue, JsValue> {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::UNDEFINED);
    };
    let constructor_key = key.as_string().as_deref() == Some("constructor");
    with_active_host(shared, Ok(JsValue::UNDEFINED), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        let key_wind = key_to_wind(scope.vm(), host, shared, key);
        scope.root(key_wind);
        let receiver_wind = v8_to_wind_in(scope.vm(), host, shared, receiver, 0);
        scope.root(receiver_wind);
        trap_crossing(scope.vm(), host, shared)?;
        let out = if receiver_wind.to_bits() == value.to_bits() {
            get_element(scope.vm(), host, value, key_wind)
        } else {
            reflect_object_get(scope.vm(), host, value, key_wind, receiver_wind)
        };
        let out = match out {
            Ok(out) => out,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        scope.root(out);
        if constructor_key {
            if let Some(intrinsic) = v8_intrinsic_constructor(scope.vm(), shared, out) {
                return Ok(intrinsic);
            }
        }
        let converted = wind_to_v8_in(scope.vm(), host, shared, out, 0);
        trap_crossing(scope.vm(), host, shared)?;
        Ok(converted)
    })
}

fn proxy_set(
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
    val: &JsValue,
    receiver: &JsValue,
) -> Result<JsValue, JsValue> {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::FALSE);
    };
    with_active_host(shared, Ok(JsValue::FALSE), |vm, host| {
        let outcome = {
            let mut scope = VmRootScope::enter(vm);
            scope.root(value);
            let key_wind = key_to_wind(scope.vm(), host, shared, key);
            scope.root(key_wind);
            let val_wind = v8_to_wind_in(scope.vm(), host, shared, val, 0);
            scope.root(val_wind);
            let receiver_wind = v8_to_wind_in(scope.vm(), host, shared, receiver, 0);
            scope.root(receiver_wind);
            trap_crossing(scope.vm(), host, shared)?;
            if receiver_wind.to_bits() == value.to_bits() {
                set_element(scope.vm(), host, value, key_wind, val_wind, false)
            } else if receiver.is_object() || receiver.is_function() {
                let bridge_receiver = shared.borrow().proxy_wind_value(receiver).is_some();
                if bridge_receiver {
                    reflect_object_set(scope.vm(), host, value, key_wind, val_wind, receiver_wind)
                } else {
                    proxy_traps::set_with_v8_receiver(
                        scope.vm(),
                        host,
                        shared,
                        value,
                        key,
                        key_wind,
                        val,
                        val_wind,
                        receiver,
                        receiver_wind,
                    )
                }
            } else {
                reflect_object_set(scope.vm(), host, value, key_wind, val_wind, receiver_wind)
            }
        };
        match outcome {
            Ok(ok) => Ok(JsValue::from_bool(ok)),
            Err(error) => result_to_v8(vm, host, shared, Err(error)),
        }
    })
}

fn proxy_get_proto(shared: &SharedRef, target: &JsValue) -> Result<JsValue, JsValue> {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::NULL);
    };
    with_active_host(shared, Ok(JsValue::NULL), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        let proto = match wind::builtins::reflect::object_get_proto(scope.vm(), host, value) {
            Ok(proto) => proto,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        let Some(proto) = proto else {
            return Ok(JsValue::NULL);
        };
        let proto = Value::from_object(proto);
        scope.root(proto);
        let converted = wind_to_v8_in(scope.vm(), host, shared, proto, 0);
        trap_crossing(scope.vm(), host, shared)?;
        Ok(converted)
    })
}

fn proxy_set_proto(
    shared: &SharedRef,
    target: &JsValue,
    proto: &JsValue,
) -> Result<JsValue, JsValue> {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::FALSE);
    };
    with_active_host(shared, Ok(JsValue::FALSE), |vm, host| {
        let outcome = {
            let mut scope = VmRootScope::enter(vm);
            scope.root(value);
            let proto_wind = v8_to_wind_in(scope.vm(), host, shared, proto, 0);
            scope.root(proto_wind);
            trap_crossing(scope.vm(), host, shared)?;
            wind::builtins::reflect::object_set_proto(
                scope.vm(),
                host,
                value,
                proto_wind.as_object(),
            )
        };
        let ok = match outcome {
            Ok(ok) => ok,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
        };
        if ok {
            if let Some(shell) = target.dyn_ref::<Object>() {
                let _ = Reflect::set_prototype_of(shell, proto);
            }
        }
        Ok(JsValue::from_bool(ok))
    })
}

pub(super) fn convert_args(
    scope: &mut VmRootScope<'_>,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    args: &JsValue,
) -> Result<Vec<Value>, JsError> {
    if args.is_undefined() {
        return Ok(Vec::new());
    }
    if glue::is_array(args).unwrap_or(false) {
        let array: &Array = args.unchecked_ref();
        let len = array.length();
        crate::js::wind_bridge::security::check_call_args_len(len)?;
        let mut out = Vec::with_capacity(len as usize);
        for index in 0..len {
            let item = v8_to_wind_in(scope.vm(), host, shared, &array.get(index), 0);
            scope.root(item);
            out.push(item);
        }
        return Ok(out);
    }
    let item = v8_to_wind_in(scope.vm(), host, shared, args, 0);
    scope.root(item);
    Ok(vec![item])
}

fn proxy_apply(
    shared: &SharedRef,
    target: &JsValue,
    this: &JsValue,
    args: &JsValue,
) -> Result<JsValue, JsValue> {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::UNDEFINED);
    };
    with_active_host(shared, Ok(JsValue::UNDEFINED), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        let this_wind = v8_to_wind_in(scope.vm(), host, shared, this, 0);
        scope.root(this_wind);
        let args_wind = match convert_args(&mut scope, host, shared, args) {
            Ok(args) => args,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        trap_crossing(scope.vm(), host, shared)?;
        // Convert before returning so the V8 proxy roots the result before the host ends the job.
        let out = scope.vm().call_value(value, this_wind, &args_wind, host);
        scope.vm().clear_crossing_stack_termination();
        result_to_v8(scope.vm(), host, shared, out)
    })
}

fn proxy_construct(
    shared: &SharedRef,
    target: &JsValue,
    args: &JsValue,
    new_target: &JsValue,
) -> Result<JsValue, JsValue> {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::UNDEFINED);
    };
    with_active_host(shared, Ok(JsValue::UNDEFINED), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        let new_target_wind = v8_to_wind_in(scope.vm(), host, shared, new_target, 0);
        scope.root(new_target_wind);
        let args_wind = match convert_args(&mut scope, host, shared, args) {
            Ok(args) => args,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        trap_crossing(scope.vm(), host, shared)?;
        let outcome =
            scope
                .vm()
                .construct_value_with_target(host, value, &args_wind, new_target_wind);
        result_to_v8(scope.vm(), host, shared, outcome)
    })
}
