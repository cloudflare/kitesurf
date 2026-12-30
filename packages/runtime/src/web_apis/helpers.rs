// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared value, object, registry, iterator and node helpers for the Web API bindings.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{
    NativeFnPtr, Vm, define_own_property, get_element, get_property, is_callable, set_property,
};

use crate::state::{
    WaveWindState, install_data, install_method, make_js_array, make_proto, type_error, with_state,
    with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::WaveNode;

// ---------------------------------------------------------------------------
// Small value / object helpers
// ---------------------------------------------------------------------------

#[inline]
pub(super) fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).copied().unwrap_or(Value::UNDEFINED)
}

#[inline]
pub(super) fn bool_val(b: bool) -> Value {
    if b { Value::TRUE } else { Value::FALSE }
}

pub(super) fn to_bool(vm: &Vm, value: Value) -> bool {
    if let Some(b) = value.as_bool() {
        return b;
    }
    if value.is_nullish() {
        return false;
    }
    if let Some(n) = value.as_f64() {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(sid) = value.as_string() {
        return vm.heap.string_len(sid) != 0;
    }
    value.is_object()
}

pub(super) fn value_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<String, JsError> {
    if value.is_string() || value.is_number() || value.is_bool() || value.is_nullish() {
        return Ok(with_js_str(vm, value, |s| s.to_owned()));
    }
    if value.is_object() {
        let atom = vm.intern("toString");
        if let Ok(func) = get_property(vm, host, value, atom)
            && is_callable(vm, func)
            && let Ok(result) = vm.call_value(func, value, &[], host)
            && !result.is_object()
        {
            return Ok(with_js_str(vm, result, |s| s.to_owned()));
        }
    }
    let string_ctor = global_value(vm, "String");
    if is_callable(vm, string_ctor) {
        let result = vm.call_value(string_ctor, Value::UNDEFINED, &[value], host)?;
        return Ok(with_js_str(vm, result, |s| s.to_owned()));
    }
    Ok(with_js_str(vm, value, |s| s.to_owned()))
}

pub(super) fn value_to_number(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<f64, JsError> {
    if let Some(i) = value.as_i32() {
        return Ok(f64::from(i));
    }
    if let Some(f) = value.as_f64() {
        return Ok(f);
    }
    if let Some(b) = value.as_bool() {
        return Ok(if b { 1.0 } else { 0.0 });
    }
    if value.is_null() {
        return Ok(0.0);
    }
    if value.is_undefined() {
        return Ok(f64::NAN);
    }
    if let Some(sid) = value.as_string() {
        let text = vm.heap.string_lossy(sid).unwrap_or_default();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(0.0);
        }
        return Ok(trimmed.parse::<f64>().unwrap_or(f64::NAN));
    }
    let number_ctor = global_value(vm, "Number");
    if is_callable(vm, number_ctor) {
        let result = vm.call_value(number_ctor, Value::UNDEFINED, &[value], host)?;
        if let Some(i) = result.as_i32() {
            return Ok(f64::from(i));
        }
        if let Some(f) = result.as_f64() {
            return Ok(f);
        }
    }
    Ok(f64::NAN)
}

pub(super) fn global_object_id(vm: &Vm) -> ObjectId {
    vm.global_object.expect("global object")
}

pub(super) fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.intern(name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .unwrap_or(Value::UNDEFINED)
}

pub(super) fn global_object_value(vm: &Vm) -> Value {
    Value::from_object(global_object_id(vm))
}

pub(super) fn get_global_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
) -> Result<Value, JsError> {
    let global = global_object_value(vm);
    let atom = vm.intern(name);
    get_property(vm, host, global, atom)
}

pub(super) fn proto_of_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
) -> Result<Option<ObjectId>, JsError> {
    let ctor = global_value(vm, ctor_name);
    if !ctor.is_object() {
        return Ok(None);
    }
    let proto = get_prop_named(vm, host, ctor, "prototype")?;
    Ok(proto.as_object())
}

pub(super) fn new_object_with_proto(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.alloc_object(SlabClass::Class2, header)
}

pub(super) fn new_object_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, ctor_name)?;
    Ok(new_object_with_proto(vm, proto))
}

pub(super) fn define_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
) {
    install_data(vm, host, target, name, value, true, false, true);
}

pub(super) fn define_hidden(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
) {
    let atom = vm.private_atom(name);
    let _ = wind::vm::define_hidden_slot(vm, target, atom, value);
}

pub(super) fn define_str_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    text: &str,
) {
    let value = str_value(vm, text);
    define_prop(vm, host, target, name, value);
}

pub(super) fn define_hidden_str(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    text: &str,
) {
    let value = str_value(vm, text);
    define_hidden(vm, host, target, name, value);
}

pub(super) fn get_hidden(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.private_atom(name);
    get_property(vm, host, Value::from_object(target), atom)
}

pub(super) fn get_hidden_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.private_atom(name);
    get_property(vm, host, target, atom)
}

pub(super) fn set_hidden(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
) -> Result<(), JsError> {
    let atom = vm.private_atom(name);
    wind::vm::define_hidden_slot(vm, target, atom, value)?;
    let _ = host;
    Ok(())
}

pub(super) fn this_obj(this: Value) -> Result<ObjectId, JsError> {
    this.as_object()
        .ok_or_else(|| type_error("Illegal invocation"))
}

pub(super) fn str_value(vm: &mut Vm, text: &str) -> Value {
    intern_js_str(vm, text)
}

pub(super) fn arg_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<String, JsError> {
    value_to_string(vm, host, arg(args, index))
}

pub(super) fn opt_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<Option<String>, JsError> {
    let value = arg(args, index);
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    Ok(Some(value_to_string(vm, host, value)?))
}

pub(super) fn get_prop_named(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.intern(name);
    get_property(vm, host, obj, atom)
}

pub(super) fn set_prop_named(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
    value: Value,
) -> Result<(), JsError> {
    let atom = vm.intern(name);
    let _ = set_property(vm, host, obj, atom, value, false)?;
    Ok(())
}

pub(super) fn get_prop_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> bool {
    if !obj.is_object() {
        return false;
    }
    match get_prop_named(vm, host, obj, name) {
        Ok(value) => to_bool(vm, value),
        Err(_) => false,
    }
}

pub(super) fn get_prop_str(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> String {
    if !obj.is_object() {
        return String::new();
    }
    match get_prop_named(vm, host, obj, name) {
        Ok(value) if !value.is_undefined() => value_to_string(vm, host, value).unwrap_or_default(),
        _ => String::new(),
    }
}

pub(super) fn promise_resolve(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "Promise");
    let resolve = get_prop_named(vm, host, ctor, "resolve")?;
    vm.call_value(resolve, ctor, &[value], host)
}

pub(super) fn promise_reject(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    reason: Value,
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "Promise");
    let reject = get_prop_named(vm, host, ctor, "reject")?;
    vm.call_value(reject, ctor, &[reason], host)
}

pub(super) fn json_stringify(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Option<String> {
    let json = global_value(vm, "JSON");
    if !json.is_object() {
        return None;
    }
    let func = get_prop_named(vm, host, json, "stringify").ok()?;
    if !is_callable(vm, func) {
        return None;
    }
    let result = vm.call_value(func, json, &[value], host).ok()?;
    if result.is_string() {
        Some(with_js_str(vm, result, |s| s.to_owned()))
    } else {
        None
    }
}

pub(super) fn json_parse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    text: &str,
) -> Result<Value, JsError> {
    let json = global_value(vm, "JSON");
    let func = get_prop_named(vm, host, json, "parse")?;
    let source = intern_js_str(vm, text);
    vm.call_value(func, json, &[source], host)
}

pub(super) fn is_array_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    if vm.heap.kind_of(id) == ObjectKind::Array {
        return true;
    }
    let atom = vm.intern("isArray");
    let array_ctor = global_value(vm, "Array");
    if let Ok(func) = get_property(vm, host, array_ctor, atom)
        && is_callable(vm, func)
        && let Ok(result) = vm.call_value(func, array_ctor, &[value], host)
    {
        return to_bool(vm, result);
    }
    false
}

pub(super) fn array_len(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> usize {
    match get_prop_named(vm, host, value, "length") {
        Ok(v) => {
            if let Some(i) = v.as_i32() {
                i.max(0) as usize
            } else if let Some(f) = v.as_f64() {
                f.max(0.0) as usize
            } else {
                0
            }
        }
        Err(_) => 0,
    }
}

// ---------------------------------------------------------------------------
// Internal registry (iterator prototype, timer delivery functions)
// ---------------------------------------------------------------------------

pub(super) const REGISTRY_KEY: &str = "__ks_webapis";

pub(super) fn registry(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<ObjectId, JsError> {
    let atom = vm.private_atom(REGISTRY_KEY);
    if let Some(id) = vm.hidden_global(atom).and_then(Value::as_object) {
        return Ok(id);
    }
    let id = {
        let __p = vm.intrinsics.object_proto;
        new_object_with_proto(vm, __p)
    };
    vm.declare_hidden(atom, Value::from_object(id));
    let _ = host;
    Ok(id)
}

pub(super) fn registry_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
) -> Result<Value, JsError> {
    let reg = registry(vm, host)?;
    get_hidden(vm, host, reg, name)
}

pub(super) fn registry_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    value: Value,
) -> Result<(), JsError> {
    let reg = registry(vm, host)?;
    set_hidden(vm, host, reg, name, value)
}

pub(super) fn iter_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let items = get_hidden(vm, host, obj, "__ks_iter_items")?;
    let idx_v = get_hidden(vm, host, obj, "__ks_iter_index")?;
    let idx = idx_v.as_i32().unwrap_or(0);
    let len = array_len(vm, host, items);
    let result = {
        let __p = vm.intrinsics.object_proto;
        new_object_with_proto(vm, __p)
    };
    if idx < 0 || (idx as usize) >= len {
        define_prop(vm, host, result, "value", Value::UNDEFINED);
        define_prop(vm, host, result, "done", Value::TRUE);
    } else {
        let item = get_element(vm, host, items, Value::from_i32(idx))?;
        set_hidden(vm, host, obj, "__ks_iter_index", Value::from_i32(idx + 1))?;
        define_prop(vm, host, result, "value", item);
        define_prop(vm, host, result, "done", Value::FALSE);
    }
    Ok(Value::from_object(result))
}

pub(super) fn iter_self(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(this)
}

pub(super) fn install_symbol_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    symbol_name: &str,
    func: NativeFnPtr,
) {
    let symbol_ctor = global_value(vm, "Symbol");
    if !symbol_ctor.is_object() {
        return;
    }
    let Ok(symbol) = get_prop_named(vm, host, symbol_ctor, symbol_name) else {
        return;
    };
    let name_atom = vm.intern(&format!("[Symbol.{symbol_name}]"));
    let function = vm.register_native(name_atom, func);
    let desc = PropDesc::data(function, true, false, true);
    let _ = define_own_property(vm, host, Value::from_object(target), symbol, &desc);
}

pub(super) fn install_symbol_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    symbol_name: &str,
    value: Value,
) {
    let symbol_ctor = global_value(vm, "Symbol");
    if !symbol_ctor.is_object() {
        return;
    }
    let Ok(symbol) = get_prop_named(vm, host, symbol_ctor, symbol_name) else {
        return;
    };
    let desc = PropDesc::data(value, true, false, true);
    let _ = define_own_property(vm, host, Value::from_object(target), symbol, &desc);
}

pub(super) fn make_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: Vec<Value>,
) -> Result<Value, JsError> {
    let proto = registry_get(vm, host, "iterProto")?.as_object();
    let array = make_js_array(vm, host, &items, None);
    let obj = new_object_with_proto(vm, proto);
    define_hidden(vm, host, obj, "__ks_iter_items", array);
    define_hidden(vm, host, obj, "__ks_iter_index", Value::from_i32(0));
    Ok(Value::from_object(obj))
}

pub(super) fn setup_iterator_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<(), JsError> {
    let proto = make_proto(vm, None);
    install_method(vm, host, proto, "next", iter_next);
    install_symbol_method(vm, host, proto, "iterator", iter_self);
    registry_set(vm, host, "iterProto", Value::from_object(proto))
}

pub(super) fn get_hidden_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    name: &str,
) -> Result<Option<String>, JsError> {
    let value = get_hidden(vm, host, obj, name)?;
    if let Some(sid) = value.as_string() {
        Ok(Some(vm.heap.string_lossy(sid).unwrap_or_default()))
    } else {
        Ok(None)
    }
}

pub(super) fn illegal_constructor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

pub(super) fn wrap_node_value(vm: &mut Vm, node: NodeId) -> Value {
    with_state_mut(|s| s.wrap_node(vm, node))
}

pub(super) fn unwrap_node_arg(vm: &Vm, value: Value) -> Result<NodeId, JsError> {
    WaveWindState::unwrap_node(vm, value).ok_or_else(|| type_error("Parameter is not of type Node"))
}

pub(super) fn get_hidden_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
) -> Result<NodeId, JsError> {
    let value = get_hidden(vm, host, obj, key)?;
    let raw = if let Some(i) = value.as_i32() {
        i as u32
    } else if let Some(f) = value.as_f64() {
        f as u32
    } else {
        return Err(type_error("Illegal invocation"));
    };
    NodeId::from_raw(raw).ok_or_else(|| type_error("Invalid node"))
}

pub(super) fn set_hidden_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
    node: NodeId,
) -> Result<(), JsError> {
    set_hidden(vm, host, obj, key, Value::from_u32(node.raw()))
}

pub(super) fn get_hidden_usize(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
) -> Result<usize, JsError> {
    let value = get_hidden(vm, host, obj, key)?;
    if let Some(i) = value.as_i32() {
        Ok(i.max(0) as usize)
    } else if let Some(f) = value.as_f64() {
        Ok(f.max(0.0) as usize)
    } else {
        Ok(0)
    }
}

pub(super) fn node_child_index(
    page: &crate::traits::WavePage,
    parent: NodeId,
    child: NodeId,
) -> usize {
    page.child_nodes(parent)
        .iter()
        .position(|&n| n == child)
        .unwrap_or(0)
}

pub(super) fn viewport_size() -> (f64, f64) {
    with_state(|s| {
        let vp = s.page.doc.viewport();
        (f64::from(vp.width), f64::from(vp.height))
    })
}
