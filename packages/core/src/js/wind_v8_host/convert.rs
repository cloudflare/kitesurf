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
use wind::vm::{
    Vm, get_element, get_own_property_desc, get_property, has_property, own_enumerable_keys,
    set_element, set_property,
};

use super::backend::V8Host;
use super::handles::SharedRef;
use crate::js::wind_bridge::WindBridgeHost;

const MAX_DEPTH: u32 = 32;

fn nested_host(shared: SharedRef) -> WindBridgeHost<V8Host> {
    WindBridgeHost::new(V8Host::from_shared(shared))
}

pub(crate) fn global_value(vm: &mut Vm, name: &str) -> Option<Value> {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).map(|binding| binding.value)
}

fn prop_named(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
) -> Option<Value> {
    let atom = vm.atoms.intern(name);
    get_property(vm, host, target, atom).ok()
}

pub(crate) fn wind_string_to_v8(vm: &Vm, id: StringId) -> JsValue {
    let units = vm.heap.string_code_units(id);
    JsValue::from(js_sys::JsString::from_char_code(&units))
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

fn wind_symbol_to_v8(id: SymbolId) -> JsValue {
    if let Some(symbol) = well_known_symbol(id.0) {
        return symbol;
    }
    let key = format!("__ks_wind_symbol_{}", id.0);
    js_sys::Symbol::for_(&key).into()
}

fn v8_symbol_to_wind(vm: &mut Vm, shared: &SharedRef, value: &JsValue) -> Value {
    for raw in 0..15u32 {
        if let Some(symbol) = well_known_symbol(raw) {
            if Object::is(value, &symbol) {
                return Value::from_symbol(SymbolId(raw));
            }
        }
    }
    let hit = shared.borrow().v8_symbols.get(value);
    if let Some(raw) = hit.as_f64() {
        return Value::from_symbol(SymbolId(raw as u32));
    }
    let id = vm.heap.alloc_symbol(None, false);
    shared
        .borrow()
        .v8_symbols
        .set(value, &JsValue::from_f64(f64::from(id.0)));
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
            return Value::from_object(id);
        }
    }
    let wrapper = vm.alloc_host_object(HostHandle::new(raw), callable);
    if let Some(id) = wrapper.as_object() {
        shared.borrow_mut().wind_objs.insert(raw, id);
    }
    wrapper
}

fn is_plain_object(value: &JsValue) -> bool {
    if !value.is_object() {
        return false;
    }
    let Ok(proto) = Reflect::get_prototype_of(value) else {
        return false;
    };
    let proto_value: JsValue = proto.into();
    if proto_value.is_null() {
        return true;
    }
    let object_proto = Object::get_prototype_of(&Object::new());
    Object::is(&proto_value, &JsValue::from(object_proto))
}

fn is_typed_array_or_buffer(value: &JsValue) -> bool {
    js_sys::ArrayBuffer::is_view(value) || value.is_instance_of::<js_sys::ArrayBuffer>()
}

fn is_enumerable_own(value: &JsValue, key: &JsValue) -> bool {
    let object: &Object = value.unchecked_ref();
    let Ok(desc) = Reflect::get_own_property_descriptor(object, key) else {
        return false;
    };
    if !desc.is_object() {
        return false;
    }
    Reflect::get(&desc, &JsValue::from_str("enumerable"))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn v8_array_to_wind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: &JsValue,
) -> Value {
    let Some(ctor) = global_value(vm, "Array") else {
        return host_object_value(vm, shared, value, false);
    };
    let Ok(out) = vm.call_value(ctor, Value::UNDEFINED, &[], host) else {
        return host_object_value(vm, shared, value, false);
    };
    let array = Array::from(value);
    for index in 0..array.length() {
        let item = array.get(index);
        let converted = v8_to_wind_in(vm, host, shared, &item, 1);
        let key = Value::from_i32(index as i32);
        if set_element(vm, host, out, key, converted, false).is_err() {
            break;
        }
    }
    out
}

fn v8_plain_object_to_wind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: &JsValue,
) -> Value {
    let Some(ctor) = global_value(vm, "Object") else {
        return host_object_value(vm, shared, value, false);
    };
    let Ok(out) = vm.call_value(ctor, Value::UNDEFINED, &[], host) else {
        return host_object_value(vm, shared, value, false);
    };
    let Ok(keys) = Reflect::own_keys(value) else {
        return out;
    };
    for index in 0..keys.length() {
        let key = keys.get(index);
        let Some(name) = key.as_string() else {
            continue;
        };
        if !is_enumerable_own(value, &key) {
            continue;
        }
        let item = Reflect::get(value, &key).unwrap_or(JsValue::UNDEFINED);
        let converted = v8_to_wind_in(vm, host, shared, &item, 1);
        let atom = vm.atoms.intern(&name);
        let _ = set_property(vm, host, out, atom, converted, false);
    }
    out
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

fn wind_uint8_to_v8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
) -> Option<JsValue> {
    let bytes = wind_bytes(vm, host, value, id)?;
    let view = js_sys::Uint8Array::new_from_slice(&bytes);
    if vm.heap.kind_of(id) == wind::heap::ObjectKind::ArrayBuffer {
        return Some(js_sys::Uint8Array::buffer(&view).into());
    }
    Some(view.into())
}

fn wind_bytes_to_wind(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: &JsValue) -> Option<Value> {
    let bytes = js_sys::Uint8Array::new(value).to_vec();
    let ctor = global_value(vm, "Uint8Array")?;
    let array_ctor = global_value(vm, "Array")?;
    let array = vm
        .call_value(array_ctor, Value::UNDEFINED, &[], host)
        .ok()?;
    for (index, byte) in bytes.iter().enumerate() {
        let key = Value::from_i32(index as i32);
        let item = Value::from_i32(i32::from(*byte));
        set_element(vm, host, array, key, item, false).ok()?;
    }
    let view = vm.construct_value(host, ctor, &[array]).ok()?;
    if value.is_instance_of::<js_sys::ArrayBuffer>() {
        return prop_named(vm, host, view, "buffer");
    }
    Some(view)
}

pub(crate) fn v8_to_wind(vm: &mut Vm, shared: &SharedRef, value: &JsValue) -> Value {
    let mut host = nested_host(shared.clone());
    v8_to_wind_in(vm, &mut host, shared, value, 0)
}

fn v8_to_wind_in(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: &JsValue,
    depth: u32,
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
    if value.is_function() {
        return host_object_value(vm, shared, value, true);
    }
    if depth >= MAX_DEPTH {
        return host_object_value(vm, shared, value, false);
    }
    if Array::is_array(value) {
        return v8_array_to_wind(vm, host, shared, value);
    }
    if is_typed_array_or_buffer(value) {
        if let Some(bytes) = wind_bytes_to_wind(vm, host, value) {
            return bytes;
        }
    }
    if is_plain_object(value) {
        return v8_plain_object_to_wind(vm, host, shared, value);
    }
    host_object_value(vm, shared, value, false)
}

pub(crate) fn wind_to_v8(vm: &mut Vm, shared: &SharedRef, value: Value) -> JsValue {
    let mut host = nested_host(shared.clone());
    wind_to_v8_in(vm, &mut host, shared, value, 0)
}

fn wind_to_v8_in(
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
        return wind_symbol_to_v8(id);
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
    let bytes = matches!(
        kind,
        wind::heap::ObjectKind::ArrayBuffer | wind::heap::ObjectKind::TypedArray
    );
    if bytes && depth < MAX_DEPTH {
        if let Some(converted) = wind_uint8_to_v8(vm, host, value, id) {
            return converted;
        }
    }
    proxy_for_value(vm, shared, value, kind)
}

fn proxy_for_value(
    vm: &mut Vm,
    shared: &SharedRef,
    value: Value,
    kind: wind::heap::ObjectKind,
) -> JsValue {
    let bits = value.to_bits();
    if let Some(existing) = shared.borrow().proxy_by_value.get(&bits).cloned() {
        return existing;
    }
    let handler = ensure_proxy_handler(shared);
    let target = proxy_target_value(kind);
    let object: &Object = handler.unchecked_ref();
    let proxy = js_sys::Proxy::new(&target, object);
    let proxy_value: JsValue = proxy.into();
    vm.native_objects.push(value);
    let mut state = shared.borrow_mut();
    state.add_proxy(value, &target);
    state.proxy_by_value.insert(bits, proxy_value.clone());
    proxy_value
}

fn proxy_target_value(kind: wind::heap::ObjectKind) -> JsValue {
    match kind {
        wind::heap::ObjectKind::Array => JsValue::from(Array::new()),
        wind::heap::ObjectKind::Closure
        | wind::heap::ObjectKind::NativeFn
        | wind::heap::ObjectKind::BoundFn => js_sys::Function::new_no_args("").into(),
        _ => JsValue::from(Object::new()),
    }
}

fn make_closure<F>(f: F) -> JsValue
where
    F: Fn(JsValue, JsValue, JsValue) -> JsValue + 'static,
{
    let closure = Closure::<dyn FnMut(JsValue, JsValue, JsValue) -> JsValue>::own_aborting(f);
    closure.into_js_value()
}

fn make_closure2<F>(f: F) -> JsValue
where
    F: Fn(JsValue, JsValue) -> JsValue + 'static,
{
    let closure = Closure::<dyn FnMut(JsValue, JsValue) -> JsValue>::own_aborting(f);
    closure.into_js_value()
}

fn make_closure1<F>(f: F) -> JsValue
where
    F: Fn(JsValue) -> JsValue + 'static,
{
    let closure = Closure::<dyn FnMut(JsValue) -> JsValue>::own_aborting(f);
    closure.into_js_value()
}

fn set_trap(handler: &Object, name: &str, trap: &JsValue) {
    let _ = Reflect::set(handler, &JsValue::from_str(name), trap);
}

fn ensure_proxy_handler(shared: &SharedRef) -> JsValue {
    if let Some(handler) = shared.borrow().proxy_handler.clone() {
        return handler;
    }
    let handler = Object::new();
    let s = shared.clone();
    let get = make_closure(move |t, k, _r| proxy_get(&s, &t, &k));
    let s = shared.clone();
    let set = make_closure(move |t, k, v| proxy_set(&s, &t, &k, &v));
    let s = shared.clone();
    let has = make_closure2(move |t, k| proxy_has(&s, &t, &k));
    let s = shared.clone();
    let own_keys = make_closure1(move |t| proxy_own_keys(&s, &t));
    let s = shared.clone();
    let gopd = make_closure2(move |t, k| proxy_gopd(&s, &t, &k));
    let s = shared.clone();
    let get_proto = make_closure1(move |t| proxy_get_proto(&s, &t));
    let s = shared.clone();
    let apply = make_closure(move |t, this, args| proxy_apply(&s, &t, &this, &args));
    let s = shared.clone();
    let construct = make_closure2(move |t, args| proxy_construct(&s, &t, &args));
    set_trap(&handler, "get", &get);
    set_trap(&handler, "set", &set);
    set_trap(&handler, "has", &has);
    set_trap(&handler, "ownKeys", &own_keys);
    set_trap(&handler, "getOwnPropertyDescriptor", &gopd);
    set_trap(&handler, "getPrototypeOf", &get_proto);
    set_trap(&handler, "apply", &apply);
    set_trap(&handler, "construct", &construct);
    let value: JsValue = handler.into();
    shared.borrow_mut().proxy_handler = Some(value.clone());
    value
}

fn proxy_value_for_target(shared: &SharedRef, target: &JsValue) -> Option<Value> {
    let raw = shared.borrow().proxy_by_target.get(target);
    let id = raw.as_f64()? as u32;
    shared.borrow().proxy_value(id)
}

fn key_to_wind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    key: &JsValue,
) -> Value {
    v8_to_wind_in(vm, host, shared, key, 0)
}

fn proxy_get(shared: &SharedRef, target: &JsValue, key: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::UNDEFINED;
    };
    crate::js::wind_v8_host::handles::with_active_vm(JsValue::UNDEFINED, |vm| {
        let mut host = nested_host(shared.clone());
        let key = key_to_wind(vm, &mut host, shared, key);
        let out = get_element(vm, &mut host, value, key).unwrap_or(Value::UNDEFINED);
        wind_to_v8_in(vm, &mut host, shared, out, 0)
    })
}

fn proxy_set(shared: &SharedRef, target: &JsValue, key: &JsValue, val: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::FALSE;
    };
    crate::js::wind_v8_host::handles::with_active_vm(JsValue::FALSE, |vm| {
        let mut host = nested_host(shared.clone());
        let key_wind = key_to_wind(vm, &mut host, shared, key);
        let val_wind = v8_to_wind_in(vm, &mut host, shared, val, 0);
        let ok = set_element(vm, &mut host, value, key_wind, val_wind, false).unwrap_or(false);
        JsValue::from_bool(ok)
    })
}

fn proxy_has(shared: &SharedRef, target: &JsValue, key: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::FALSE;
    };
    let Some(name) = key.as_string() else {
        return JsValue::FALSE;
    };
    crate::js::wind_v8_host::handles::with_active_vm(JsValue::FALSE, |vm| {
        let mut host = nested_host(shared.clone());
        let atom = vm.atoms.intern(&name);
        let found = has_property(vm, &mut host, value, atom).unwrap_or(false);
        JsValue::from_bool(found)
    })
}

fn proxy_own_keys(shared: &SharedRef, target: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Array::new().into();
    };
    crate::js::wind_v8_host::handles::with_active_vm(JsValue::from(Array::new()), |vm| {
        let mut host = nested_host(shared.clone());
        let keys = own_enumerable_keys(vm, &mut host, value).unwrap_or_default();
        let out = Array::new();
        for key in keys {
            let converted = wind_to_v8_in(vm, &mut host, shared, key, 0);
            out.push(&converted);
        }
        out.into()
    })
}

fn set_field(object: &Object, name: &str, value: &JsValue) {
    let _ = Reflect::set(object, &JsValue::from_str(name), value);
}

fn descriptor_to_v8(
    desc: PropDesc,
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
) -> JsValue {
    let object = Object::new();
    if let Some(value) = desc.value {
        let v8 = wind_to_v8_in(vm, host, shared, value, 0);
        set_field(&object, "value", &v8);
    }
    if let Some(get) = desc.get {
        let v8 = wind_to_v8_in(vm, host, shared, get, 0);
        set_field(&object, "get", &v8);
    }
    if let Some(set) = desc.set {
        let v8 = wind_to_v8_in(vm, host, shared, set, 0);
        set_field(&object, "set", &v8);
    }
    if let Some(writable) = desc.writable {
        set_field(&object, "writable", &JsValue::from_bool(writable));
    }
    if let Some(enumerable) = desc.enumerable {
        set_field(&object, "enumerable", &JsValue::from_bool(enumerable));
    }
    if let Some(configurable) = desc.configurable {
        set_field(&object, "configurable", &JsValue::from_bool(configurable));
    }
    object.into()
}

fn proxy_gopd(shared: &SharedRef, target: &JsValue, key: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::UNDEFINED;
    };
    crate::js::wind_v8_host::handles::with_active_vm(JsValue::UNDEFINED, |vm| {
        let mut host = nested_host(shared.clone());
        let key_wind = key_to_wind(vm, &mut host, shared, key);
        let desc = get_own_property_desc(vm, &mut host, value, key_wind)
            .ok()
            .flatten();
        match desc {
            Some(desc) => descriptor_to_v8(desc, vm, &mut host, shared),
            None => JsValue::UNDEFINED,
        }
    })
}

fn proxy_get_proto(shared: &SharedRef, target: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::NULL;
    };
    crate::js::wind_v8_host::handles::with_active_vm(JsValue::NULL, |vm| {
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

fn convert_args(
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

fn proxy_apply(shared: &SharedRef, target: &JsValue, this: &JsValue, args: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::UNDEFINED;
    };
    crate::js::wind_v8_host::handles::with_active_vm(JsValue::UNDEFINED, |vm| {
        let mut host = nested_host(shared.clone());
        let this_wind = v8_to_wind_in(vm, &mut host, shared, this, 0);
        let args_wind = convert_args(vm, &mut host, shared, args);
        let out = vm
            .call_value(value, this_wind, &args_wind, &mut host)
            .unwrap_or(Value::UNDEFINED);
        wind_to_v8_in(vm, &mut host, shared, out, 0)
    })
}

fn proxy_construct(shared: &SharedRef, target: &JsValue, args: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::UNDEFINED;
    };
    crate::js::wind_v8_host::handles::with_active_vm(JsValue::UNDEFINED, |vm| {
        let mut host = nested_host(shared.clone());
        let args_wind = convert_args(vm, &mut host, shared, args);
        let out = vm
            .construct_value(&mut host, value, &args_wind)
            .unwrap_or(Value::UNDEFINED);
        wind_to_v8_in(vm, &mut host, shared, out, 0)
    })
}
