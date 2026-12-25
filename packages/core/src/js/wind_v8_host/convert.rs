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
use wind::DefaultHost;
use wind::vm::{Vm, define_own_property, get_element, get_property, set_element};

use super::backend::V8Host;
use super::classes;
use super::construct_result::result_to_v8;
use super::glue::{self, V8Kind, object_id};
use super::handles::{
    SharedRef, V8_ARRAY_METHODS, V8_ERROR_NAMES, wind_error_intrinsic, with_active_vm,
};
use super::proxy_traps;
use crate::js::wind_bridge::{BridgeCaches, WindBridgeHost, strings};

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

/// Runs `run` on a host built from a parked cache set, then parks the caches again.
pub(super) fn with_bridge_host<T>(
    shared: &SharedRef,
    vm: &mut Vm,
    run: impl FnOnce(&mut Vm, &mut WindBridgeHost<V8Host>) -> T,
) -> T {
    let caches = {
        let mut state = shared.borrow_mut();
        state.spare_caches.pop()
    }
    .unwrap_or_else(BridgeCaches::new);
    let mut host = WindBridgeHost::with_caches(V8Host::from_shared(shared.clone()), caches);
    let result = run(vm, &mut host);
    if host.v8_exit(vm).is_ok() {
        let mut caches = host.into_caches();
        caches.clear_parked();
        let mut state = shared.borrow_mut();
        if state.spare_caches.len() < MAX_SPARE_CACHES {
            state.spare_caches.push(caches);
        }
    }
    result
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
    vm.global_binding(atom).map(|binding| binding.value)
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
    }
    classes::wind_class_to_v8(vm, shared, id)
}

fn utf16_to_v8(units: &[u16]) -> JsValue {
    if units.len() <= UTF16_CHUNK_UNITS {
        return JsValue::from(js_sys::JsString::from_char_code(units));
    }
    let parts = Array::new();
    for chunk in units.chunks(UTF16_CHUNK_UNITS) {
        let part: JsValue = js_sys::JsString::from_char_code(chunk).into();
        parts.push(&part);
    }
    parts.join("").into()
}

/// The V8 string for the name of a property, which can have lone surrogates.
pub(super) fn name_to_v8(name: &str) -> JsValue {
    if wind::names::has_stand_in(name) {
        return utf16_to_v8(&wind::names::to_units(name));
    }
    JsValue::from_str(name)
}

pub(crate) fn wind_string_to_v8(vm: &mut Vm, id: StringId) -> JsValue {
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
pub(super) fn well_known_symbol_ids() -> js_sys::Map<JsValue, JsValue> {
    let ids = js_sys::Map::new_typed();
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
    if let Some(existing) = shared.borrow().wind_sym_to_v8.get(&id.0).cloned() {
        return existing;
    }
    vm.heap.pin_symbol(id);
    let description = vm
        .heap
        .symbol(id)
        .and_then(|data| data.description)
        .map_or(JsValue::UNDEFINED, |text| wind_string_to_v8(vm, text));
    let symbol = glue::new_symbol(&description);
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
                    attach_host_proto(vm, shared, value, id);
                }
                return Value::from_object(id);
            }
        }
    }
    let wrapper = vm.alloc_host_object(HostHandle::new(raw), callable);
    if let Some(id) = wrapper.as_object() {
        if !callable {
            attach_host_proto(vm, shared, value, id);
        }
        shared.borrow_mut().wind_objs.insert(raw, id);
    }
    wrapper
}

pub(super) fn v8_intrinsic_proto(
    vm: &mut Vm,
    shared: &SharedRef,
    value: &JsValue,
) -> Option<Value> {
    let position = shared.borrow().intrinsic_position(value)?;
    intrinsic_to_wind(vm, shared, position)
}

/// Translates the V8 intrinsic at `position`, in the order of `V8IntrinsicSnapshot::capture`.
fn intrinsic_to_wind(vm: &mut Vm, shared: &SharedRef, position: u32) -> Option<Value> {
    let index = shared.borrow().v8_classes.intrinsic_index(position);
    let Some(index) = index else {
        return classes::class_at(vm, position);
    };
    let proto = match index {
        0 => vm.intrinsics.object_proto,
        1 => vm.intrinsics.array_proto,
        2 => vm.intrinsics.function_proto,
        3 => vm.intrinsics.error_proto,
        4..=9 => wind_error_intrinsic(vm, V8_ERROR_NAMES[index - 4]),
        10..=15 => return global_value(vm, V8_ERROR_NAMES[index - 10]),
        16..=19 => return global_value(vm, ["Function", "Object", "Array", "Error"][index - 16]),
        24..=25 => return global_value(vm, ["JSON", "Math"][index - 24]),
        _ => {
            let method = vm.atoms.intern(V8_ARRAY_METHODS.get(index - 20)?);
            let proto = Value::from_object(vm.intrinsics.array_proto?);
            return get_property(vm, &mut DefaultHost, proto, method).ok();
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
    let text = value.as_string().unwrap_or_default();
    // UTF-8 cannot hold half of a surrogate pair, so the copy has this character instead.
    if text.contains('\u{fffd}') {
        let js: &js_sys::JsString = value.unchecked_ref();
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
    classified_to_wind(vm, &mut DefaultHost, shared, value, kind)
}

pub(super) fn v8_to_wind_in(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: &JsValue,
    _depth: u32,
) -> Value {
    let kind = shared.borrow().classify(value);
    classified_to_wind(vm, host, shared, value, kind)
}

fn classified_to_wind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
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
        V8Kind::Intrinsic(position) => intrinsic_to_wind(vm, shared, position),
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
    if kind == wind::heap::ObjectKind::Date {
        let ms = f64::from_bits(vm.heap.header(id).payload);
        return js_sys::Date::new(&JsValue::from_f64(ms)).into();
    }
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
    let callable = wind::vm::is_callable(vm, value);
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
        proxy_traps::sync_function_shell_meta(vm, host, shared, &target, value);
    }
    let object: &Object = handler.unchecked_ref();
    let proxy = js_sys::Proxy::new(&target, object);
    let proxy_value: JsValue = proxy.into();
    glue::mark_proxy(&proxy_value);
    let root = vm.host_roots.add(value);
    let mut state = shared.borrow_mut();
    state.add_proxy(value, root, &target, &proxy_value);
    proxy_value
}

pub(super) fn make_fallible_closure<F>(f: F) -> JsValue
where
    F: Fn(JsValue, JsValue, JsValue) -> Result<JsValue, JsValue> + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue, JsValue) -> Result<JsValue, JsValue>>::own_aborting(f)
        .into_js_value()
}

fn make_fallible_closure1<F>(f: F) -> JsValue
where
    F: Fn(JsValue) -> Result<JsValue, JsValue> + 'static,
{
    Closure::<dyn Fn(JsValue) -> Result<JsValue, JsValue>>::own_aborting(f).into_js_value()
}

fn make_fallible_closure2<F>(f: F) -> JsValue
where
    F: Fn(JsValue, JsValue) -> Result<JsValue, JsValue> + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue) -> Result<JsValue, JsValue>>::own_aborting(f).into_js_value()
}

fn make_fallible_closure3<F>(f: F) -> JsValue
where
    F: Fn(JsValue, JsValue, JsValue) -> Result<JsValue, JsValue> + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue, JsValue) -> Result<JsValue, JsValue>>::own_aborting(f)
        .into_js_value()
}

fn make_fallible_closure4<F>(f: F) -> JsValue
where
    F: Fn(JsValue, JsValue, JsValue, JsValue) -> Result<JsValue, JsValue> + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue, JsValue, JsValue) -> Result<JsValue, JsValue>>::own_aborting(
        f,
    )
    .into_js_value()
}

pub(super) fn set_trap(handler: &Object, name: &str, trap: &JsValue) {
    let _ = Reflect::set(handler, &JsValue::from_str(name), trap);
}

fn ensure_proxy_handler(shared: &SharedRef) -> JsValue {
    if let Some(handler) = shared.borrow().proxy_handler.clone() {
        return handler;
    }
    let handler = Object::new();
    let s = shared.clone();
    // Plain integers, so that a read does not call back into JavaScript to unpack them.
    let read_fast =
        Closure::<dyn Fn(u32, u32) -> Result<JsValue, JsValue>>::own_aborting(move |id, n| {
            proxy_get_named(&s, id, n)
        })
        .into_js_value();
    let s = shared.clone();
    let read_slow = make_fallible_closure(move |t, k, r| proxy_get(&s, &t, &k, &r));
    let s = shared.clone();
    let describe =
        Closure::<dyn Fn(JsValue, JsValue, i32) -> Result<JsValue, JsValue>>::own_aborting(
            move |t: JsValue, k: JsValue, name| proxy_traps::proxy_gopd(&s, &t, &k, name),
        )
        .into_js_value();
    let s = shared.clone();
    let remember_name =
        Closure::<dyn Fn(u32, JsValue) -> bool>::own_aborting(move |n, k: JsValue| {
            remember(&s, n, &k)
        })
        .into_js_value();
    let (targets, proxies) = {
        let state = shared.borrow();
        let targets: JsValue = AsRef::<JsValue>::as_ref(&state.proxy_by_target).clone();
        let proxies: JsValue = AsRef::<JsValue>::as_ref(&state.proxy_ids).clone();
        (targets, proxies)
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
    let s = shared.clone();
    let set = make_fallible_closure4(move |t, k, v, r| proxy_set(&s, &t, &k, &v, &r));
    let s = shared.clone();
    let has = make_fallible_closure2(move |t, k| proxy_traps::proxy_has(&s, &t, &k));
    let s = shared.clone();
    let own_keys = make_fallible_closure1(move |t| proxy_traps::proxy_own_keys(&s, &t));
    let s = shared.clone();
    let define =
        make_fallible_closure(move |t, k, d| proxy_traps::proxy_define_property(&s, &t, &k, &d));
    let s = shared.clone();
    let delete = make_fallible_closure2(move |t, k| proxy_traps::proxy_delete_property(&s, &t, &k));
    let s = shared.clone();
    let is_ext = make_fallible_closure1(move |t| proxy_traps::proxy_is_extensible(&s, &t));
    let s = shared.clone();
    let prev_ext = make_fallible_closure1(move |t| proxy_traps::proxy_prevent_extensions(&s, &t));
    let s = shared.clone();
    let get_proto = make_fallible_closure1(move |t| proxy_get_proto(&s, &t));
    let s = shared.clone();
    let set_proto = make_fallible_closure2(move |t, p| proxy_set_proto(&s, &t, &p));
    let s = shared.clone();
    let apply = make_fallible_closure(move |t, this, args| proxy_apply(&s, &t, &this, &args));
    let s = shared.clone();
    let construct = make_fallible_closure3(move |t, args, new_target| {
        proxy_construct(&s, &t, &args, &new_target)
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

fn v8_intrinsic_constructor(vm: &Vm, value: Value) -> Option<JsValue> {
    let id = value.as_object()?;
    if !vm.heap.is_live(id) {
        return None;
    }
    if vm.heap.kind_of(id) != wind::heap::ObjectKind::NativeFn {
        return None;
    }
    let native = vm.natives.get(vm.heap.header(id).aux_u32 as usize)?;
    if !vm
        .global_binding(native.name)
        .is_some_and(|binding| binding.value.to_bits() == value.to_bits())
    {
        return None;
    }
    let name = vm.atoms.resolve(native.name)?;
    let candidate = Reflect::get(&super::global_this(), &JsValue::from_str(name)).ok()?;
    candidate.is_function().then_some(candidate)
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
        let base = vm.enter_roots();
        vm.root_temp(value);
        let key_wind = key_to_wind(vm, host, shared, key);
        vm.root_temp(key_wind);
        let receiver_wind = v8_to_wind_in(vm, host, shared, receiver, 0);
        vm.root_temp(receiver_wind);
        let out = if receiver_wind.to_bits() == value.to_bits() {
            get_element(vm, host, value, key_wind)
        } else {
            reflect_object_get(vm, host, value, key_wind, receiver_wind)
        };
        vm.exit_roots(base);
        let out = match out {
            Ok(out) => out,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
        };
        if constructor_key {
            if let Some(intrinsic) = v8_intrinsic_constructor(vm, out) {
                return Ok(intrinsic);
            }
        }
        Ok(wind_to_v8_in(vm, host, shared, out, 0))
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
        let base = vm.enter_roots();
        vm.root_temp(value);
        let key_wind = key_to_wind(vm, host, shared, key);
        vm.root_temp(key_wind);
        let val_wind = v8_to_wind_in(vm, host, shared, val, 0);
        vm.root_temp(val_wind);
        let receiver_wind = v8_to_wind_in(vm, host, shared, receiver, 0);
        vm.root_temp(receiver_wind);
        let outcome = if receiver_wind.to_bits() == value.to_bits() {
            set_element(vm, host, value, key_wind, val_wind, false)
        } else if receiver.is_object() || receiver.is_function() {
            let bridge_receiver = shared.borrow().proxy_wind_value(receiver).is_some();
            if bridge_receiver {
                reflect_object_set(vm, host, value, key_wind, val_wind, receiver_wind)
            } else {
                proxy_traps::set_with_v8_receiver(
                    vm,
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
            reflect_object_set(vm, host, value, key_wind, val_wind, receiver_wind)
        };
        vm.exit_roots(base);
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
        let proto = match wind::builtins::reflect::object_get_proto(vm, host, value) {
            Ok(proto) => proto,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
        };
        let Some(proto) = proto else {
            return Ok(JsValue::NULL);
        };
        Ok(wind_to_v8_in(
            vm,
            host,
            shared,
            Value::from_object(proto),
            0,
        ))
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
        let base = vm.enter_roots();
        vm.root_temp(value);
        let proto_wind = v8_to_wind_in(vm, host, shared, proto, 0);
        vm.root_temp(proto_wind);
        let outcome =
            wind::builtins::reflect::object_set_proto(vm, host, value, proto_wind.as_object());
        vm.exit_roots(base);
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
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    args: &JsValue,
) -> Vec<Value> {
    if args.is_undefined() {
        return Vec::new();
    }
    if Array::is_array(args) {
        let array = Array::from(args);
        return (0..array.length())
            .map(|index| v8_to_wind_in(vm, host, shared, &array.get(index), 0))
            .collect();
    }
    vec![v8_to_wind_in(vm, host, shared, args, 0)]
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
        let this_wind = v8_to_wind_in(vm, host, shared, this, 0);
        let args_wind = convert_args(vm, host, shared, args);
        // Convert before returning so the V8 proxy roots the result before the host ends the job.
        let out = vm.call_value(value, this_wind, &args_wind, host);
        result_to_v8(vm, host, shared, out)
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
        let new_target_wind = v8_to_wind_in(vm, host, shared, new_target, 0);
        vm.with_rooted([new_target_wind], |vm| {
            let args_wind = convert_args(vm, host, shared, args);
            let outcome = vm.construct_value_with_target(host, value, &args_wind, new_target_wind);
            result_to_v8(vm, host, shared, outcome)
        })
    })
}
