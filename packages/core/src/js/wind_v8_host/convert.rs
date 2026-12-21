// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bidirectional conversion between V8 values and Wind values, with Wind objects exposed to V8
//! through shared Proxy traps.

use js_sys::{Array, Object, Reflect};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wind::builtins::bigint_ops;
use wind::host::{HostHandle, HostHooks, PropDesc};
use wind::value::{ObjectId, StringId, SymbolId, Value};
use wind::vm::{Vm, get_element, get_property, set_element};

use super::backend::V8Host;
use super::handles::{SharedRef, V8_ERROR_NAMES, wind_error_intrinsic};
use super::proxy_traps;
use crate::js::wind_bridge::WindBridgeHost;

#[path = "convert_helpers.rs"]
mod helpers;

pub(super) use helpers::{closure_declared_length, host_object_for_slot};
use helpers::{attach_host_proto, js_has_surrogates, wind_string_lossy};

const MAX_DEPTH: u32 = 32;
const UTF16_CHUNK_UNITS: usize = 8192;
const FAST_JS_STRING_UNITS: u32 = 1024;

pub(super) fn nested_host(shared: SharedRef) -> WindBridgeHost<V8Host> {
    WindBridgeHost::new(V8Host::from_shared(shared))
}

pub(crate) fn global_value(vm: &mut Vm, name: &str) -> Option<Value> {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).map(|binding| binding.value)
}

pub(super) fn prop_named(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
) -> Option<Value> {
    let atom = vm.atoms.intern(name);
    get_property(vm, host, target, atom).ok()
}

fn v8_global_proto(name: &str) -> Option<JsValue> {
    let global = js_sys::global();
    let ctor = Reflect::get(&global, &JsValue::from_str(name)).ok()?;
    let proto = Reflect::get(&ctor, &JsValue::from_str("prototype")).ok()?;
    proto.is_object().then_some(proto)
}

fn wind_intrinsic_to_v8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: Value,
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
    if vm.intrinsics.regexp_proto == Some(id) {
        return v8_global_proto("RegExp");
    }
    if vm.heap.kind_of(id) == wind::heap::ObjectKind::NativeFn {
        if let Some(method) = proxy_traps::function_prototype_method(vm, host, shared, id) {
            return Some(method);
        }
    }
    if vm.heap.header(id).flags & wind::heap::FLAG_IS_PROTO == 0 {
        return None;
    }
    let proto_atom = vm.atoms.intern("prototype");
    for name in ["Map", "Set", "Date", "Promise"] {
        let Some(ctor) = global_value(vm, name) else {
            continue;
        };
        let Some(proto) = get_property(vm, host, ctor, proto_atom).ok() else {
            continue;
        };
        if proto.to_bits() == value.to_bits() {
            return v8_global_proto(name);
        }
    }
    None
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
    let symbol = match raw {
        0 => js_sys::Symbol::iterator(),
        1 => js_sys::Symbol::async_iterator(),
        2 => js_sys::Symbol::to_string_tag(),
        3 => js_sys::Symbol::to_primitive(),
        4 => js_sys::Symbol::has_instance(),
        5 => js_sys::Symbol::is_concat_spreadable(),
        6 => js_sys::Symbol::species(),
        7 => js_sys::Symbol::match_(),
        9 => js_sys::Symbol::replace(),
        10 => js_sys::Symbol::search(),
        11 => js_sys::Symbol::split(),
        12 => js_sys::Symbol::unscopables(),
        13 => js_sys::Symbol::dispose(),
        14 => js_sys::Symbol::async_dispose(),
        _ => return None,
    };
    Some(symbol.into())
}

fn fresh_v8_symbol(description: &str) -> JsValue {
    let ctor = Reflect::get(&js_sys::global(), &JsValue::from_str("Symbol"))
        .ok()
        .and_then(|value| value.dyn_into::<js_sys::Function>().ok());
    if let Some(ctor) = ctor {
        let args = Array::of1(&JsValue::from_str(description));
        if let Ok(symbol) = Reflect::apply(&ctor, &JsValue::UNDEFINED, &args) {
            return symbol;
        }
    }
    js_sys::Symbol::for_(description).into()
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
    let description = format!("__ks_wind_symbol_{}", id.0);
    let symbol = fresh_v8_symbol(&description);
    let mut state = shared.borrow_mut();
    state.wind_sym_to_v8.insert(id.0, symbol.clone());
    state
        .v8_sym_to_wind
        .set(&symbol, &JsValue::from_f64(f64::from(id.0)));
    symbol
}

fn v8_symbol_to_wind(vm: &mut Vm, shared: &SharedRef, value: &JsValue) -> Value {
    for raw in 0..15u32 {
        if let Some(symbol) = well_known_symbol(raw) {
            if Object::is(value, &symbol) {
                return Value::from_symbol(SymbolId(raw));
            }
        }
    }
    if let Ok(sym) = value.clone().dyn_into::<js_sys::Symbol>() {
        if let Some(key) = js_sys::Symbol::key_for(&sym).as_string() {
            let id = wind::builtins::symbol::symbol_for_key(vm, &key);
            return Value::from_symbol(id);
        }
    }
    let existing = shared.borrow().v8_sym_to_wind.get(value).as_f64();
    if let Some(raw) = existing {
        return Value::from_symbol(SymbolId(raw as u32));
    }
    let id = vm.heap.alloc_symbol(None, false);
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
        let header = vm.heap.header(id);
        if vm.heap.is_live(id)
            && header.kind == wind::heap::ObjectKind::Host
            && header.host_handle().raw() == raw
        {
            if !callable && header.proto.is_none() {
                attach_host_proto(vm, shared, value, id);
            }
            return Value::from_object(id);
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
    let state = shared.borrow();
    if Object::is(value, &state.v8_object_proto) {
        return Some(Value::from_object(vm.intrinsics.object_proto?));
    }
    if Object::is(value, &state.v8_array_proto) {
        return Some(Value::from_object(vm.intrinsics.array_proto?));
    }
    if Object::is(value, &state.v8_function_proto) {
        return Some(Value::from_object(vm.intrinsics.function_proto?));
    }
    if Object::is(value, &state.v8_error_proto) {
        return Some(Value::from_object(vm.intrinsics.error_proto?));
    }
    for (index, name) in V8_ERROR_NAMES.iter().enumerate() {
        if Object::is(value, &state.v8_error_protos[index]) {
            return wind_error_intrinsic(vm, name).map(Value::from_object);
        }
        if Object::is(value, &state.v8_error_ctors[index]) {
            drop(state);
            return global_value(vm, name);
        }
    }
    if Object::is(value, &state.v8_function_ctor) {
        drop(state);
        return global_value(vm, "Function");
    }
    if Object::is(value, &state.v8_object_ctor) {
        drop(state);
        return global_value(vm, "Object");
    }
    if Object::is(value, &state.v8_array_ctor) {
        drop(state);
        return global_value(vm, "Array");
    }
    if Object::is(value, &state.v8_error_ctor) {
        drop(state);
        return global_value(vm, "Error");
    }
    let array_method = if Object::is(value, &state.v8_array_entries) {
        Some("entries")
    } else if Object::is(value, &state.v8_array_keys) {
        Some("keys")
    } else if Object::is(value, &state.v8_array_values) {
        Some("values")
    } else if Object::is(value, &state.v8_array_for_each) {
        Some("forEach")
    } else {
        None
    };
    drop(state);
    if let Some(name) = array_method {
        let proto = Value::from_object(vm.intrinsics.array_proto?);
        let atom = vm.atoms.intern(name);
        return get_property(vm, &mut wind::DefaultHost, proto, atom).ok();
    }
    None
}

fn read_wind_bytes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, view: Value) -> Option<Vec<u8>> {
    let length = prop_named(vm, host, view, "length")?.as_f64()? as usize;
    let mut bytes = Vec::with_capacity(length);
    for index in 0..length {
        let key = Value::from_i32(index as i32);
        let value = get_element(vm, host, view, key).ok()?;
        bytes.push(value.as_f64()? as u8);
    }
    Some(bytes)
}

fn wind_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
) -> Option<Vec<u8>> {
    let kind = vm.heap.kind_of(id);
    let ctor = global_value(vm, "Uint8Array")?;
    if kind == wind::heap::ObjectKind::ArrayBuffer {
        let view = vm.construct_value(host, ctor, &[value]).ok()?;
        return read_wind_bytes(vm, host, view);
    }
    if kind != wind::heap::ObjectKind::TypedArray {
        return None;
    }
    let buffer = prop_named(vm, host, value, "buffer")?;
    let offset = prop_named(vm, host, value, "byteOffset")?.as_f64()? as i32;
    let length = prop_named(vm, host, value, "byteLength")?.as_f64()? as i32;
    let view = vm
        .construct_value(
            host,
            ctor,
            &[buffer, Value::from_i32(offset), Value::from_i32(length)],
        )
        .or_else(|_| vm.construct_value(host, ctor, &[value]))
        .ok()?;
    read_wind_bytes(vm, host, view)
}

#[derive(Clone, Copy)]
enum V8TypedArray {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
    Float16,
    BigInt64,
    BigUint64,
}

impl V8TypedArray {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "Int8Array" => Self::Int8,
            "Uint8Array" => Self::Uint8,
            "Uint8ClampedArray" => Self::Uint8Clamped,
            "Int16Array" => Self::Int16,
            "Uint16Array" => Self::Uint16,
            "Int32Array" => Self::Int32,
            "Uint32Array" => Self::Uint32,
            "Float32Array" => Self::Float32,
            "Float64Array" => Self::Float64,
            "Float16Array" => Self::Float16,
            "BigInt64Array" => Self::BigInt64,
            "BigUint64Array" => Self::BigUint64,
            _ => return None,
        })
    }

    fn elem_size(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 | Self::BigInt64 | Self::BigUint64 => 8,
        }
    }

    fn view(self, buffer: &JsValue, length: u32) -> JsValue {
        match self {
            Self::Int8 => {
                js_sys::Int8Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::Uint8 => {
                js_sys::Uint8Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::Uint8Clamped => {
                js_sys::Uint8ClampedArray::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::Int16 => {
                js_sys::Int16Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::Uint16 => {
                js_sys::Uint16Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::Int32 => {
                js_sys::Int32Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::Uint32 => {
                js_sys::Uint32Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::Float32 => {
                js_sys::Float32Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::Float64 => {
                js_sys::Float64Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::Float16 => {
                js_sys::Float16Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::BigInt64 => {
                js_sys::BigInt64Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
            Self::BigUint64 => {
                js_sys::BigUint64Array::new_with_byte_offset_and_length(buffer, 0, length).into()
            }
        }
    }
}

fn wind_typed_array_kind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Option<V8TypedArray> {
    let ctor = prop_named(vm, host, value, "constructor")?;
    let name_value = prop_named(vm, host, ctor, "name")?;
    let name = wind_string_lossy(vm, name_value)?;
    V8TypedArray::from_name(&name)
}

fn wind_uint8_to_v8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
) -> Option<JsValue> {
    let bytes = wind_bytes(vm, host, value, id)?;
    let byte_len = u32::try_from(bytes.len()).ok()?;
    let buffer_js: JsValue = js_sys::ArrayBuffer::new(byte_len).into();
    let bytes_view = js_sys::Uint8Array::new(&buffer_js);
    bytes_view.copy_from(&bytes);
    if vm.heap.kind_of(id) == wind::heap::ObjectKind::ArrayBuffer {
        return Some(buffer_js);
    }
    let Some(kind) = wind_typed_array_kind(vm, host, value) else {
        return Some(bytes_view.into());
    };
    let length = u32::try_from(bytes.len() / kind.elem_size()).ok()?;
    Some(kind.view(&buffer_js, length))
}

pub(crate) fn v8_to_wind(vm: &mut Vm, shared: &SharedRef, value: &JsValue) -> Value {
    super::handles::drain_pending_proxy_drops(vm, shared);
    let mut host = nested_host(shared.clone());
    v8_to_wind_in(vm, &mut host, shared, value, 0)
}

pub(super) fn v8_to_wind_in(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: &JsValue,
    _depth: u32,
) -> Value {
    if value.is_undefined() {
        return Value::UNDEFINED;
    }
    if value.is_null() {
        return Value::NULL;
    }
    if let Some(flag) = value.as_bool() {
        return if flag { Value::TRUE } else { Value::FALSE };
    }
    if let Some(number) = value.as_f64() {
        return Value::from_number(number);
    }
    if value.is_string() {
        let js: &js_sys::JsString = value.unchecked_ref();
        if js.length() >= FAST_JS_STRING_UNITS && !js_has_surrogates(value) {
            if let Some(text) = value.as_string() {
                let mut scratch = Vec::new();
                let id =
                    crate::js::wind_bridge::strings::intern_utf8(vm, text.as_bytes(), &mut scratch);
                return Value::from_string(id);
            }
        }
        let units: Vec<u16> = js.iter().collect();
        let mut scratch = Vec::new();
        let id = crate::js::wind_bridge::strings::intern_units(vm, &units, &mut scratch);
        return Value::from_string(id);
    }
    if value.is_symbol() {
        return v8_symbol_to_wind(vm, shared, value);
    }
    if value.is_bigint() {
        return v8_bigint_to_wind(vm, value);
    }
    if let Some(wind_value) = shared.borrow().proxy_wind_value(value) {
        return wind_value;
    }
    if let Some(proto) = v8_intrinsic_proto(vm, shared, value) {
        return proto;
    }
    if value.is_function() {
        return host_object_value(vm, shared, value, true);
    }
    host_object_value(vm, shared, value, false)
}

pub(crate) fn wind_to_v8(vm: &mut Vm, shared: &SharedRef, value: Value) -> JsValue {
    super::handles::drain_pending_proxy_drops(vm, shared);
    let mut host = nested_host(shared.clone());
    wind_to_v8_in(vm, &mut host, shared, value, 0)
}

pub(super) fn wind_to_v8_in(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: Value,
    depth: u32,
) -> JsValue {
    if value.is_undefined() {
        return JsValue::UNDEFINED;
    }
    if value.is_null() {
        return JsValue::NULL;
    }
    if let Some(flag) = value.as_bool() {
        return JsValue::from_bool(flag);
    }
    if let Some(number) = value.as_f64() {
        return JsValue::from_f64(number);
    }
    if let Some(id) = value.as_string() {
        return wind_string_to_v8(vm, id);
    }
    if let Some(id) = value.as_symbol() {
        return wind_symbol_to_v8(vm, shared, id);
    }
    if let Some(id) = value.as_bigint() {
        return wind_bigint_to_v8(vm, id);
    }
    let Some(id) = value.as_object() else {
        return JsValue::UNDEFINED;
    };
    let header = vm.heap.header(id);
    if header.kind == wind::heap::ObjectKind::Host {
        let raw = header.host_handle().raw();
        let stored = shared.borrow().lookup(raw);
        return stored.unwrap_or(JsValue::UNDEFINED);
    }
    let kind = header.kind;
    if kind == wind::heap::ObjectKind::Date {
        let ms = f64::from_bits(vm.heap.header(id).payload);
        return js_sys::Date::new(&JsValue::from_f64(ms)).into();
    }
    let bytes = matches!(
        kind,
        wind::heap::ObjectKind::ArrayBuffer | wind::heap::ObjectKind::TypedArray
    );
    if bytes && depth < MAX_DEPTH {
        if let Some(converted) = wind_uint8_to_v8(vm, host, value, id) {
            return converted;
        }
    }
    if let Some(intrinsic) = wind_intrinsic_to_v8(vm, host, shared, value, id) {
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
    let dead = {
        let state = shared.borrow();
        if let Some(slot) = state.proxy_by_value.get(&bits) {
            if let Some(existing) = slot.weak.deref() {
                return existing;
            }
            true
        } else {
            false
        }
    };
    if dead {
        shared.borrow_mut().proxy_by_value.remove(&bits);
    }
    let handler = ensure_proxy_handler(shared);
    let target = proxy_target_value(kind);
    if matches!(
        kind,
        wind::heap::ObjectKind::Closure
            | wind::heap::ObjectKind::NativeFn
            | wind::heap::ObjectKind::BoundFn
    ) {
        proxy_traps::sync_function_shell_meta(vm, host, shared, &target, value, None);
    }
    let object: &Object = handler.unchecked_ref();
    let proxy = js_sys::Proxy::new(&target, object);
    let proxy_value: JsValue = proxy.into();
    vm.native_objects.push(value);
    let mut state = shared.borrow_mut();
    state.add_proxy(value, &target, &proxy_value);
    proxy_value
}

fn proxy_target_value(kind: wind::heap::ObjectKind) -> JsValue {
    match kind {
        wind::heap::ObjectKind::Array => JsValue::from(Array::new()),
        wind::heap::ObjectKind::Closure
        | wind::heap::ObjectKind::NativeFn
        | wind::heap::ObjectKind::BoundFn => proxy_traps::function_proxy_target(),
        _ => JsValue::from(Object::new()),
    }
}

pub(super) fn make_closure<F>(f: F) -> JsValue
where
    F: Fn(JsValue, JsValue, JsValue) -> JsValue + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue, JsValue) -> JsValue>::own_aborting(f).into_js_value()
}

fn make_closure4<F>(f: F) -> JsValue
where
    F: Fn(JsValue, JsValue, JsValue, JsValue) -> JsValue + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue, JsValue, JsValue) -> JsValue>::own_aborting(f)
        .into_js_value()
}

pub(super) fn make_fallible_closure<F>(f: F) -> JsValue
where
    F: Fn(JsValue, JsValue, JsValue) -> Result<JsValue, JsValue> + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue, JsValue) -> Result<JsValue, JsValue>>::own_aborting(f)
        .into_js_value()
}

pub(super) fn make_closure2<F>(f: F) -> JsValue
where
    F: Fn(JsValue, JsValue) -> JsValue + 'static,
{
    Closure::<dyn Fn(JsValue, JsValue) -> JsValue>::own_aborting(f).into_js_value()
}

fn make_closure1<F>(f: F) -> JsValue
where
    F: Fn(JsValue) -> JsValue + 'static,
{
    Closure::<dyn Fn(JsValue) -> JsValue>::own_aborting(f).into_js_value()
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
    let get = make_closure(move |t, k, r| proxy_get(&s, &t, &k, &r));
    let s = shared.clone();
    let set = make_closure4(move |t, k, v, r| proxy_set(&s, &t, &k, &v, &r));
    let s = shared.clone();
    let has = make_closure2(move |t, k| proxy_traps::proxy_has(&s, &t, &k));
    let s = shared.clone();
    let own_keys = make_closure1(move |t| proxy_traps::proxy_own_keys(&s, &t));
    let s = shared.clone();
    let gopd = make_closure2(move |t, k| proxy_traps::proxy_gopd(&s, &t, &k));
    let s = shared.clone();
    let define = make_closure(move |t, k, d| proxy_traps::proxy_define_property(&s, &t, &k, &d));
    let s = shared.clone();
    let delete = make_closure2(move |t, k| proxy_traps::proxy_delete_property(&s, &t, &k));
    let s = shared.clone();
    let is_ext = make_closure1(move |t| proxy_traps::proxy_is_extensible(&s, &t));
    let s = shared.clone();
    let prev_ext = make_closure1(move |t| proxy_traps::proxy_prevent_extensions(&s, &t));
    let s = shared.clone();
    let get_proto = make_closure1(move |t| proxy_get_proto(&s, &t));
    let s = shared.clone();
    let apply = make_fallible_closure(move |t, this, args| proxy_apply(&s, &t, &this, &args));
    let s = shared.clone();
    let construct = make_closure2(move |t, args| proxy_construct(&s, &t, &args));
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
    set_trap(&handler, "apply", &apply);
    set_trap(&handler, "construct", &construct);
    let value: JsValue = handler.into();
    shared.borrow_mut().proxy_handler = Some(value.clone());
    value
}

pub(super) fn proxy_value_for_target(shared: &SharedRef, target: &JsValue) -> Option<Value> {
    let raw = shared.borrow().proxy_by_target.get(target);
    let id = raw.as_f64()? as u32;
    shared.borrow().proxy_value(id)
}

pub(super) fn key_to_wind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    key: &JsValue,
) -> Value {
    v8_to_wind_in(vm, host, shared, key, 0)
}

fn v8_intrinsic_constructor(vm: &Vm, value: Value) -> Option<JsValue> {
    let id = value.as_object()?;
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
    let candidate = Reflect::get(&js_sys::global(), &JsValue::from_str(name)).ok()?;
    candidate.is_function().then_some(candidate)
}

pub(super) fn ensure_closure_meta(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    key: &JsValue,
    key_wind: Value,
) {
    if !matches!(key.as_string().as_deref(), Some("length" | "name")) {
        return;
    }
    let Some(id) = value.as_object() else {
        return;
    };
    if vm.heap.kind_of(id) != wind::heap::ObjectKind::Closure {
        return;
    }
    // Wind installs closure length and name lazily; an empty define triggers that setup.
    let _ = wind::vm::define_own_property(vm, host, value, key_wind, &PropDesc::default());
}

fn proxy_get(shared: &SharedRef, target: &JsValue, key: &JsValue, receiver: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::UNDEFINED;
    };
    let constructor_key = key.as_string().as_deref() == Some("constructor");
    crate::js::wind_v8_host::handles::with_active_vm(shared, JsValue::UNDEFINED, |vm| {
        let mut host = nested_host(shared.clone());
        let key_wind = key_to_wind(vm, &mut host, shared, key);
        let receiver_wind = v8_to_wind_in(vm, &mut host, shared, receiver, 0);
        ensure_closure_meta(vm, &mut host, value, key, key_wind);
        let mut out = if receiver_wind.to_bits() == value.to_bits() {
            get_element(vm, &mut host, value, key_wind).unwrap_or(Value::UNDEFINED)
        } else {
            proxy_traps::reflect_call(vm, &mut host, "get", &[value, key_wind, receiver_wind])
                .unwrap_or(Value::UNDEFINED)
        };
        if key.as_string().as_deref() == Some("length") {
            if let Some(observed) = out.as_f64() {
                if let Some(length) = closure_declared_length(vm, &mut host, value, observed) {
                    out = Value::from_number(length);
                }
            }
        }
        if constructor_key {
            if let Some(intrinsic) = v8_intrinsic_constructor(vm, out) {
                return intrinsic;
            }
            return wind_to_v8_in(vm, &mut host, shared, out, 0);
        }
        if proxy_traps::is_wind_callable(vm, out) {
            if let Some(id) = out.as_object() {
                if let Some(intrinsic) = wind_intrinsic_to_v8(vm, &mut host, shared, out, id) {
                    return intrinsic;
                }
            }
            let name_hint = key.as_string();
            return proxy_traps::bound_method(
                vm,
                &mut host,
                shared,
                value,
                out,
                target,
                name_hint.as_deref(),
            );
        }
        wind_to_v8_in(vm, &mut host, shared, out, 0)
    })
}

fn proxy_set(
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
    val: &JsValue,
    receiver: &JsValue,
) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::FALSE;
    };
    crate::js::wind_v8_host::handles::with_active_vm(shared, JsValue::FALSE, |vm| {
        let mut host = nested_host(shared.clone());
        let key_wind = key_to_wind(vm, &mut host, shared, key);
        let val_wind = v8_to_wind_in(vm, &mut host, shared, val, 0);
        let receiver_wind = v8_to_wind_in(vm, &mut host, shared, receiver, 0);
        let ok = if receiver_wind.to_bits() == value.to_bits() {
            set_element(vm, &mut host, value, key_wind, val_wind, false).unwrap_or(false)
        } else if receiver.is_object() || receiver.is_function() {
            let bridge_receiver = shared.borrow().proxy_wind_value(receiver).is_some();
            if bridge_receiver {
                proxy_traps::reflect_call(
                    vm,
                    &mut host,
                    "set",
                    &[value, key_wind, val_wind, receiver_wind],
                )
                .and_then(|result| result.as_bool())
                .unwrap_or(false)
            } else {
                proxy_traps::set_with_v8_receiver(
                    vm,
                    &mut host,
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
            proxy_traps::reflect_call(
                vm,
                &mut host,
                "set",
                &[value, key_wind, val_wind, receiver_wind],
            )
            .and_then(|result| result.as_bool())
            .unwrap_or(false)
        };
        JsValue::from_bool(ok)
    })
}

fn proxy_get_proto(shared: &SharedRef, target: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::NULL;
    };
    crate::js::wind_v8_host::handles::with_active_vm(shared, JsValue::NULL, |vm| {
        let Some(id) = value.as_object() else {
            return JsValue::NULL;
        };
        let Some(proto) = vm.heap.proto_of(id) else {
            return JsValue::NULL;
        };
        let mut host = nested_host(shared.clone());
        wind_to_v8_in(vm, &mut host, shared, Value::from_object(proto), 0)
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
    crate::js::wind_v8_host::handles::with_active_vm(shared, Ok(JsValue::UNDEFINED), |vm| {
        let mut host = nested_host(shared.clone());
        let this_wind = v8_to_wind_in(vm, &mut host, shared, this, 0);
        let args_wind = convert_args(vm, &mut host, shared, args);
        let out = vm.call_value(value, this_wind, &args_wind, &mut host);
        let _ = wind::builtins::promise::drain_microtasks(vm, &mut host, 4096);
        match out {
            Ok(v) => {
                shared.borrow_mut().clear_v8_errors();
                Ok(wind_to_v8_in(vm, &mut host, shared, v, 0))
            }
            Err(error) => {
                let rt = super::runtime::RuntimeError::from_js(&error, None, Some(shared));
                Err(super::runtime::error_to_js(&rt))
            }
        }
    })
}

fn proxy_construct(shared: &SharedRef, target: &JsValue, args: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::UNDEFINED;
    };
    crate::js::wind_v8_host::handles::with_active_vm(shared, JsValue::UNDEFINED, |vm| {
        let mut host = nested_host(shared.clone());
        let args_wind = convert_args(vm, &mut host, shared, args);
        let out = vm
            .construct_value(&mut host, value, &args_wind)
            .unwrap_or(Value::UNDEFINED);
        shared.borrow_mut().clear_v8_errors();
        wind_to_v8_in(vm, &mut host, shared, out, 0)
    })
}
