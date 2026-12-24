// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Window and Web Platform APIs installed directly on Wind's global object.
//! Native Rust functions back events, timers, URL, storage, media queries, network,
//! ranges, observers, and the browser singletons (navigator/performance/crypto/console).

use markup5ever::LocalName;
use rustc_hash::FxHashMap;
use url::Url;
use wave_dom::element::NamespaceId;
use wave_dom::{NodeId, NodeKind};
use wind::error::{ErrorKind, JsError};
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::host::{HostHooks, PropDesc};
use wind::module::runtime::{error_value, take_thrown_value};
use wind::value::{ObjectId, Value};
use wind::vm::{
    NativeFnPtr, Vm, define_own_property, get_element, get_own_property_desc, get_property,
    is_callable, own_property_keys, set_element, set_property,
};

use crate::events::{EventRegistry, TargetKey, event_category_bit, invoke_listener};
use crate::state::{
    HostObjData, WaveWindState, alloc_host_with_proto, install_accessor, install_ctor,
    install_data, install_method, make_dom_rect, make_js_array, make_proto, type_error, with_state,
    with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveCharacterData, WaveDocument, WaveElement, WaveGeometry, WaveNode};

// ---------------------------------------------------------------------------
// Small value / object helpers
// ---------------------------------------------------------------------------

#[inline]
fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).copied().unwrap_or(Value::UNDEFINED)
}

#[inline]
fn bool_val(b: bool) -> Value {
    if b { Value::TRUE } else { Value::FALSE }
}

fn to_bool(vm: &Vm, value: Value) -> bool {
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
        return !vm.heap.strings.is_empty(sid);
    }
    value.is_object()
}

fn value_to_string(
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

fn value_to_number(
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
        let text = vm.heap.strings.to_rust_string_lossy(sid);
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

fn global_object_id(vm: &Vm) -> ObjectId {
    vm.global_object.expect("global object")
}

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.intern(name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .unwrap_or(Value::UNDEFINED)
}

fn global_object_value(vm: &Vm) -> Value {
    Value::from_object(global_object_id(vm))
}

fn get_global_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
) -> Result<Value, JsError> {
    let global = global_object_value(vm);
    let atom = vm.intern(name);
    get_property(vm, host, global, atom)
}

fn proto_of_global(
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

fn new_object_with_proto(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.alloc_object(SlabClass::Class2, header)
}

fn new_object_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, ctor_name)?;
    Ok(new_object_with_proto(vm, proto))
}

fn define_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
) {
    install_data(vm, host, target, name, value, true, false, true);
}

fn define_hidden(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
) {
    install_data(vm, host, target, name, value, true, false, true);
}

fn define_str_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    text: &str,
) {
    let value = str_value(vm, text);
    define_prop(vm, host, target, name, value);
}

fn define_hidden_str(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    text: &str,
) {
    let value = str_value(vm, text);
    define_hidden(vm, host, target, name, value);
}

fn get_hidden(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.intern(name);
    get_property(vm, host, Value::from_object(target), atom)
}

fn set_hidden(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
) -> Result<(), JsError> {
    let atom = vm.intern(name);
    set_property(vm, host, Value::from_object(target), atom, value, false)?;
    Ok(())
}

fn this_obj(this: Value) -> Result<ObjectId, JsError> {
    this.as_object()
        .ok_or_else(|| type_error("Illegal invocation"))
}

fn str_value(vm: &mut Vm, text: &str) -> Value {
    intern_js_str(vm, text)
}

fn arg_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<String, JsError> {
    value_to_string(vm, host, arg(args, index))
}

fn opt_string(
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

fn get_prop_named(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.intern(name);
    get_property(vm, host, obj, atom)
}

fn set_prop_named(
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

fn get_prop_bool(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, name: &str) -> bool {
    if !obj.is_object() {
        return false;
    }
    match get_prop_named(vm, host, obj, name) {
        Ok(value) => to_bool(vm, value),
        Err(_) => false,
    }
}

fn get_prop_f64(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, name: &str) -> f64 {
    if !obj.is_object() {
        return f64::NAN;
    }
    match get_prop_named(vm, host, obj, name) {
        Ok(value) => value_to_number(vm, host, value).unwrap_or(f64::NAN),
        Err(_) => f64::NAN,
    }
}

fn get_prop_str(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, name: &str) -> String {
    if !obj.is_object() {
        return String::new();
    }
    match get_prop_named(vm, host, obj, name) {
        Ok(value) if !value.is_undefined() => value_to_string(vm, host, value).unwrap_or_default(),
        _ => String::new(),
    }
}

fn promise_resolve(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "Promise");
    let resolve = get_prop_named(vm, host, ctor, "resolve")?;
    vm.call_value(resolve, ctor, &[value], host)
}

fn promise_reject(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    reason: Value,
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "Promise");
    let reject = get_prop_named(vm, host, ctor, "reject")?;
    vm.call_value(reject, ctor, &[reason], host)
}

fn json_stringify(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Option<String> {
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

fn json_parse(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, text: &str) -> Result<Value, JsError> {
    let json = global_value(vm, "JSON");
    let func = get_prop_named(vm, host, json, "parse")?;
    let source = intern_js_str(vm, text);
    vm.call_value(func, json, &[source], host)
}

fn is_array_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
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

fn array_len(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> usize {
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

const REGISTRY_KEY: &str = "__ks_webapis";

fn registry(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<ObjectId, JsError> {
    let global = global_object_id(vm);
    let value = get_prop_named(vm, host, Value::from_object(global), REGISTRY_KEY)?;
    if let Some(id) = value.as_object() {
        return Ok(id);
    }
    let id = {
        let __p = vm.intrinsics.object_proto;
        new_object_with_proto(vm, __p)
    };
    install_data(
        vm,
        host,
        global,
        REGISTRY_KEY,
        Value::from_object(id),
        false,
        false,
        true,
    );
    Ok(id)
}

fn registry_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> Result<Value, JsError> {
    let reg = registry(vm, host)?;
    get_hidden(vm, host, reg, name)
}

fn registry_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    value: Value,
) -> Result<(), JsError> {
    let reg = registry(vm, host)?;
    set_hidden(vm, host, reg, name, value)
}

fn iter_next(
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

fn iter_self(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(this)
}

fn install_symbol_method(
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

fn install_symbol_data(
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

fn make_iterator(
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

fn setup_iterator_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    let proto = make_proto(vm, None);
    install_method(vm, host, proto, "next", iter_next);
    install_symbol_method(vm, host, proto, "iterator", iter_self);
    registry_set(vm, host, "iterProto", Value::from_object(proto))
}

// ---------------------------------------------------------------------------
// Event hierarchy
// ---------------------------------------------------------------------------

macro_rules! field_bool {
    ($vm:expr, $host:expr, $init:expr, $obj:expr, $name:literal, $default:expr) => {{
        let __v = bool_val(init_bool($vm, $host, $init, $name, $default)?);
        define_prop($vm, $host, $obj, $name, __v);
    }};
}

macro_rules! field_num {
    ($vm:expr, $host:expr, $init:expr, $obj:expr, $name:literal, $default:expr) => {{
        let __v = Value::from_number(init_number($vm, $host, $init, $name, $default)?);
        define_prop($vm, $host, $obj, $name, __v);
    }};
}

macro_rules! field_str {
    ($vm:expr, $host:expr, $init:expr, $obj:expr, $name:literal, $default:expr) => {{
        let __v = init_string($vm, $host, $init, $name, $default)?;
        define_prop($vm, $host, $obj, $name, __v);
    }};
}

macro_rules! field_val {
    ($vm:expr, $host:expr, $init:expr, $obj:expr, $name:literal, $default:expr) => {{
        let __v = init_value($vm, $host, $init, $name, $default)?;
        define_prop($vm, $host, $obj, $name, __v);
    }};
}

fn init_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    name: &str,
    default: bool,
) -> Result<bool, JsError> {
    if !init.is_object() {
        return Ok(default);
    }
    let value = get_prop_named(vm, host, init, name)?;
    if value.is_undefined() {
        return Ok(default);
    }
    Ok(to_bool(vm, value))
}

fn init_number(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    name: &str,
    default: f64,
) -> Result<f64, JsError> {
    if !init.is_object() {
        return Ok(default);
    }
    let value = get_prop_named(vm, host, init, name)?;
    if value.is_undefined() {
        return Ok(default);
    }
    value_to_number(vm, host, value)
}

fn init_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    name: &str,
    default: &str,
) -> Result<Value, JsError> {
    if !init.is_object() {
        return Ok(str_value(vm, default));
    }
    let value = get_prop_named(vm, host, init, name)?;
    if value.is_undefined() {
        return Ok(str_value(vm, default));
    }
    if value.is_string() {
        return Ok(value);
    }
    let text = value_to_string(vm, host, value)?;
    Ok(str_value(vm, &text))
}

fn init_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    name: &str,
    default: Value,
) -> Result<Value, JsError> {
    if !init.is_object() {
        return Ok(default);
    }
    let value = get_prop_named(vm, host, init, name)?;
    if value.is_undefined() {
        Ok(default)
    } else {
        Ok(value)
    }
}

fn validate_view_value(vm: &Vm, view: Value) -> Result<Value, JsError> {
    if view.is_undefined() || view.is_null() {
        return Ok(Value::NULL);
    }
    let Some(obj) = view.as_object() else {
        return Err(type_error(
            "Failed to construct 'UIEvent': member view is not of type Window.",
        ));
    };
    if vm.global_object != Some(obj) {
        return Err(type_error(
            "Failed to construct 'UIEvent': member view is not of type Window.",
        ));
    }
    Ok(view)
}

fn init_view(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, init: Value) -> Result<Value, JsError> {
    if !init.is_object() {
        return Ok(Value::NULL);
    }
    let view = get_prop_named(vm, host, init, "view")?;
    validate_view_value(vm, view)
}

fn init_ui_event_fields(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    obj: ObjectId,
) -> Result<(), JsError> {
    let view = init_view(vm, host, init)?;
    define_prop(vm, host, obj, "view", view);
    let detail = Value::from_number(init_number(vm, host, init, "detail", 0.0)?);
    define_prop(vm, host, obj, "detail", detail);
    Ok(())
}

fn init_arg_num(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<f64, JsError> {
    let value = arg(args, index);
    if value.is_undefined() {
        return Ok(0.0);
    }
    value_to_number(vm, host, value)
}

macro_rules! event_ctor_fn {
    ($name:ident, $kind:literal, |$vm:ident, $host:ident, $init:ident, $obj:ident| $($body:tt)*) => {
        fn $name(
            $vm: &mut Vm,
            $host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let event_type = if args.is_empty() {
                String::new()
            } else {
                value_to_string($vm, $host, arg(args, 0))?
            };
            let $init = arg(args, 1);
            let bubbles = init_bool($vm, $host, $init, "bubbles", false)?;
            let cancelable = init_bool($vm, $host, $init, "cancelable", false)?;
            let $obj = new_event_base($vm, $host, $kind, &event_type, bubbles, cancelable)?;
            $($body)*
            Ok(Value::from_object($obj))
        }
    };
}

fn init_event_defaults(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId, kind: &str) {
    let set_bool = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str, value: bool| {
        define_prop(vm, host, obj, name, bool_val(value));
    };
    let set_num = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str, value: f64| {
        define_prop(vm, host, obj, name, Value::from_number(value));
    };
    let set_str = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str, value: &str| {
        let v = str_value(vm, value);
        define_prop(vm, host, obj, name, v);
    };
    let set_null = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str| {
        define_prop(vm, host, obj, name, Value::NULL);
    };
    if matches!(
        kind,
        "UIEvent"
            | "FocusEvent"
            | "MouseEvent"
            | "WheelEvent"
            | "DragEvent"
            | "PointerEvent"
            | "KeyboardEvent"
            | "CompositionEvent"
            | "TextEvent"
            | "InputEvent"
            | "TouchEvent"
    ) {
        set_null(vm, host, "view");
        set_num(vm, host, "detail", 0.0);
    }
    match kind {
        "CustomEvent" => set_null(vm, host, "detail"),
        "UIEvent" => {}
        "MouseEvent" | "WheelEvent" | "DragEvent" | "PointerEvent" => {
            set_num(vm, host, "screenX", 0.0);
            set_num(vm, host, "screenY", 0.0);
            set_num(vm, host, "clientX", 0.0);
            set_num(vm, host, "clientY", 0.0);
            set_num(vm, host, "pageX", 0.0);
            set_num(vm, host, "pageY", 0.0);
            set_num(vm, host, "offsetX", 0.0);
            set_num(vm, host, "offsetY", 0.0);
            set_num(vm, host, "x", 0.0);
            set_num(vm, host, "y", 0.0);
            set_num(vm, host, "button", 0.0);
            set_num(vm, host, "buttons", 0.0);
            set_num(vm, host, "which", 0.0);
            set_num(vm, host, "movementX", 0.0);
            set_num(vm, host, "movementY", 0.0);
            set_null(vm, host, "relatedTarget");
            set_bool(vm, host, "ctrlKey", false);
            set_bool(vm, host, "shiftKey", false);
            set_bool(vm, host, "altKey", false);
            set_bool(vm, host, "metaKey", false);
            if kind == "WheelEvent" {
                set_num(vm, host, "deltaX", 0.0);
                set_num(vm, host, "deltaY", 0.0);
                set_num(vm, host, "deltaZ", 0.0);
                set_num(vm, host, "deltaMode", 0.0);
            }
            if kind == "DragEvent" {
                set_null(vm, host, "dataTransfer");
            }
            if kind == "PointerEvent" {
                set_num(vm, host, "pointerId", 0.0);
                set_str(vm, host, "pointerType", "");
                set_bool(vm, host, "isPrimary", false);
                set_num(vm, host, "width", 1.0);
                set_num(vm, host, "height", 1.0);
                set_num(vm, host, "pressure", 0.0);
                set_num(vm, host, "tangentialPressure", 0.0);
                set_num(vm, host, "tiltX", 0.0);
                set_num(vm, host, "tiltY", 0.0);
                set_num(vm, host, "twist", 0.0);
            }
        }
        "KeyboardEvent" => {
            set_str(vm, host, "key", "");
            set_str(vm, host, "code", "");
            set_num(vm, host, "keyCode", 0.0);
            set_num(vm, host, "which", 0.0);
            set_num(vm, host, "charCode", 0.0);
            set_bool(vm, host, "ctrlKey", false);
            set_bool(vm, host, "shiftKey", false);
            set_bool(vm, host, "altKey", false);
            set_bool(vm, host, "metaKey", false);
            set_bool(vm, host, "repeat", false);
            set_bool(vm, host, "isComposing", false);
            set_num(vm, host, "location", 0.0);
        }
        "FocusEvent" => set_null(vm, host, "relatedTarget"),
        "InputEvent" => {
            set_null(vm, host, "data");
            set_str(vm, host, "inputType", "");
            set_bool(vm, host, "isComposing", false);
        }
        "TouchEvent" => {
            let empty = make_js_array(vm, host, &[], None);
            define_prop(vm, host, obj, "touches", empty);
            define_prop(vm, host, obj, "targetTouches", empty);
            define_prop(vm, host, obj, "changedTouches", empty);
            set_bool(vm, host, "ctrlKey", false);
            set_bool(vm, host, "shiftKey", false);
            set_bool(vm, host, "altKey", false);
            set_bool(vm, host, "metaKey", false);
        }
        "CompositionEvent" | "TextEvent" => set_str(vm, host, "data", ""),
        "GamepadEvent" => set_null(vm, host, "gamepad"),
        "AnimationEvent" => {
            set_str(vm, host, "animationName", "");
            set_num(vm, host, "elapsedTime", 0.0);
            set_str(vm, host, "pseudoElement", "");
        }
        "TransitionEvent" => {
            set_str(vm, host, "propertyName", "");
            set_num(vm, host, "elapsedTime", 0.0);
            set_str(vm, host, "pseudoElement", "");
        }
        "ErrorEvent" => {
            set_str(vm, host, "message", "");
            set_str(vm, host, "filename", "");
            set_num(vm, host, "lineno", 0.0);
            set_num(vm, host, "colno", 0.0);
            set_null(vm, host, "error");
        }
        "ProgressEvent" => {
            set_bool(vm, host, "lengthComputable", false);
            set_num(vm, host, "loaded", 0.0);
            set_num(vm, host, "total", 0.0);
        }
        "PopStateEvent" => set_null(vm, host, "state"),
        "HashChangeEvent" => {
            set_str(vm, host, "oldURL", "");
            set_str(vm, host, "newURL", "");
        }
        "MessageEvent" => {
            set_null(vm, host, "data");
            set_str(vm, host, "origin", "");
            set_str(vm, host, "lastEventId", "");
            set_null(vm, host, "source");
            let ports = make_js_array(vm, host, &[], None);
            define_prop(vm, host, obj, "ports", ports);
        }
        "StorageEvent" => {
            set_null(vm, host, "key");
            set_null(vm, host, "oldValue");
            set_null(vm, host, "newValue");
            set_str(vm, host, "url", "");
            set_null(vm, host, "storageArea");
        }
        "PageTransitionEvent" => set_bool(vm, host, "persisted", false),
        "PromiseRejectionEvent" => {
            set_null(vm, host, "promise");
            define_prop(vm, host, obj, "reason", Value::UNDEFINED);
        }
        "ClipboardEvent" => set_null(vm, host, "clipboardData"),
        "SubmitEvent" => set_null(vm, host, "submitter"),
        "MediaQueryListEvent" => {
            set_str(vm, host, "media", "");
            set_bool(vm, host, "matches", false);
        }
        _ => {}
    }
}

fn new_event_base(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    kind: &str,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> Result<ObjectId, JsError> {
    let proto = match proto_of_global(vm, host, kind)? {
        Some(p) => Some(p),
        None => with_state(|s| s.protos.event),
    };
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "type", event_type);
    define_prop(vm, host, obj, "bubbles", bool_val(bubbles));
    define_prop(vm, host, obj, "cancelable", bool_val(cancelable));
    define_prop(vm, host, obj, "composed", Value::FALSE);
    define_prop(vm, host, obj, "defaultPrevented", Value::FALSE);
    define_prop(vm, host, obj, "target", Value::NULL);
    define_prop(vm, host, obj, "srcElement", Value::NULL);
    define_prop(vm, host, obj, "currentTarget", Value::NULL);
    define_prop(vm, host, obj, "eventPhase", Value::from_i32(0));
    define_prop(vm, host, obj, "isTrusted", Value::FALSE);
    let now = with_state(|s| s.timers.now_ms);
    define_prop(vm, host, obj, "timeStamp", Value::from_number(now));
    define_hidden(vm, host, obj, "__ks_stopPropagation", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_stopImmediatePropagation", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_dispatching", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_initialized", Value::TRUE);
    let kind_val = str_value(vm, kind);
    define_hidden(vm, host, obj, "__ks_kind", kind_val);
    let path = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_path", path);
    init_event_defaults(vm, host, obj, kind);
    Ok(obj)
}

pub fn create_event_obj(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    kind: &str,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> Value {
    let kind = match kind {
        "HTMLEvents" => "Event",
        "UIEvents" => "UIEvent",
        "MouseEvents" => "MouseEvent",
        "KeyboardEvents" => "KeyboardEvent",
        "FocusEvents" => "FocusEvent",
        "InputEvents" => "InputEvent",
        "MessageEvents" => "MessageEvent",
        "StorageEvents" => "StorageEvent",
        "PopStateEvent" => "PopStateEvent",
        other => other,
    };
    match new_event_base(vm, host, kind, event_type, bubbles, cancelable) {
        Ok(id) => {
            let _ = set_prop_named(vm, host, Value::from_object(id), "isTrusted", Value::TRUE);
            Value::from_object(id)
        }
        Err(_) => Value::NULL,
    }
}

fn event_prevent_default(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _obj = this_obj(this)?;
    let cancelable = get_prop_named(vm, host, this, "cancelable")?;
    if to_bool(vm, cancelable) {
        let _ = set_prop_named(vm, host, this, "defaultPrevented", Value::TRUE);
    }
    Ok(Value::UNDEFINED)
}

fn event_stop_propagation(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_stopPropagation", Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

fn event_stop_immediate_propagation(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_stopPropagation", Value::TRUE)?;
    set_hidden(vm, host, obj, "__ks_stopImmediatePropagation", Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

fn event_composed_path(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let path = get_hidden(vm, host, obj, "__ks_path")?;
    if path.is_object() {
        return Ok(path);
    }
    Ok(make_js_array(vm, host, &[], None))
}

fn apply_init_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    obj: ObjectId,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> Result<(), JsError> {
    let type_val = str_value(vm, event_type);
    let _ = set_prop_named(vm, host, this, "type", type_val);
    let _ = set_prop_named(vm, host, this, "bubbles", bool_val(bubbles));
    let _ = set_prop_named(vm, host, this, "cancelable", bool_val(cancelable));
    let _ = set_prop_named(vm, host, this, "defaultPrevented", Value::FALSE);
    let _ = set_prop_named(vm, host, this, "target", Value::NULL);
    let _ = set_prop_named(vm, host, this, "srcElement", Value::NULL);
    let _ = set_prop_named(vm, host, this, "currentTarget", Value::NULL);
    let _ = set_prop_named(vm, host, this, "eventPhase", Value::from_i32(0));
    set_hidden(vm, host, obj, "__ks_stopPropagation", Value::FALSE)?;
    set_hidden(vm, host, obj, "__ks_stopImmediatePropagation", Value::FALSE)?;
    set_hidden(vm, host, obj, "__ks_dispatching", Value::FALSE)?;
    set_hidden(vm, host, obj, "__ks_initialized", Value::TRUE)?;
    let empty = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_path", empty)?;
    Ok(())
}

fn event_init_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initEvent' on 'Event': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    Ok(Value::UNDEFINED)
}

fn custom_event_init_custom_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initCustomEvent' on 'CustomEvent': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    let detail = if args.len() > 3 && !arg(args, 3).is_undefined() {
        arg(args, 3)
    } else {
        Value::NULL
    };
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    let _ = set_prop_named(vm, host, this, "detail", detail);
    Ok(Value::UNDEFINED)
}

fn ui_event_init_ui_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initUIEvent' on 'UIEvent': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    let view = validate_view_value(vm, arg(args, 3))?;
    let _ = set_prop_named(vm, host, this, "view", view);
    let detail = Value::from_number(init_arg_num(vm, host, args, 4)?);
    let _ = set_prop_named(vm, host, this, "detail", detail);
    Ok(Value::UNDEFINED)
}

fn mouse_event_init_mouse_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initMouseEvent' on 'MouseEvent': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    let view = validate_view_value(vm, arg(args, 3))?;
    let _ = set_prop_named(vm, host, this, "view", view);
    for (name, index) in [
        ("detail", 4usize),
        ("screenX", 5),
        ("screenY", 6),
        ("clientX", 7),
        ("clientY", 8),
        ("button", 13),
    ] {
        let value = Value::from_number(init_arg_num(vm, host, args, index)?);
        let _ = set_prop_named(vm, host, this, name, value);
    }
    for (name, index) in [
        ("ctrlKey", 9usize),
        ("altKey", 10),
        ("shiftKey", 11),
        ("metaKey", 12),
    ] {
        let value = bool_val(to_bool(vm, arg(args, index)));
        let _ = set_prop_named(vm, host, this, name, value);
    }
    let related = arg(args, 14);
    let related = if related.is_undefined() {
        Value::NULL
    } else {
        related
    };
    let _ = set_prop_named(vm, host, this, "relatedTarget", related);
    Ok(Value::UNDEFINED)
}

fn keyboard_event_init_keyboard_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initKeyboardEvent' on 'KeyboardEvent': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    let view = validate_view_value(vm, arg(args, 3))?;
    let _ = set_prop_named(vm, host, this, "view", view);
    let key = if arg(args, 4).is_undefined() {
        str_value(vm, "")
    } else {
        let s = arg_string(vm, host, args, 4)?;
        str_value(vm, &s)
    };
    let _ = set_prop_named(vm, host, this, "key", key);
    let location = Value::from_number(init_arg_num(vm, host, args, 5)?);
    let _ = set_prop_named(vm, host, this, "location", location);
    let modifiers = if arg(args, 6).is_undefined() {
        String::new()
    } else {
        arg_string(vm, host, args, 6)?
    };
    let tokens: Vec<&str> = modifiers.split_ascii_whitespace().collect();
    let has = |name: &str| tokens.iter().any(|t| *t == name);
    for (field, value) in [
        ("ctrlKey", has("Control") || has("Accel")),
        ("altKey", has("Alt")),
        ("shiftKey", has("Shift")),
        ("metaKey", has("Meta")),
    ] {
        let value = bool_val(value);
        let _ = set_prop_named(vm, host, this, field, value);
    }
    let repeat = bool_val(to_bool(vm, arg(args, 7)));
    let _ = set_prop_named(vm, host, this, "repeat", repeat);
    Ok(Value::UNDEFINED)
}

fn event_cancel_bubble_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    Ok(get_hidden(vm, host, obj, "__ks_stopPropagation")?)
}

fn event_cancel_bubble_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    if to_bool(vm, arg(args, 0)) {
        set_hidden(vm, host, obj, "__ks_stopPropagation", Value::TRUE)?;
    }
    Ok(Value::UNDEFINED)
}

fn event_return_value_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _obj = this_obj(this)?;
    let prevented = get_prop_named(vm, host, this, "defaultPrevented")?;
    Ok(bool_val(!to_bool(vm, prevented)))
}

fn event_return_value_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let _obj = this_obj(this)?;
    let value = arg(args, 0);
    if !to_bool(vm, value) {
        let cancelable = get_prop_named(vm, host, this, "cancelable")?;
        if to_bool(vm, cancelable) {
            let _ = set_prop_named(vm, host, this, "defaultPrevented", Value::TRUE);
        }
    }
    Ok(Value::UNDEFINED)
}

fn mouse_get_modifier_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let key = arg_string(vm, host, args, 0)?;
    let field = match key.as_str() {
        "Control" => "ctrlKey",
        "Shift" => "shiftKey",
        "Alt" => "altKey",
        "Meta" => "metaKey",
        _ => return Ok(Value::FALSE),
    };
    let value = get_prop_named(vm, host, this, field)?;
    Ok(bool_val(to_bool(vm, value)))
}

fn keyboard_get_modifier_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let key = arg_string(vm, host, args, 0)?;
    let field = match key.as_str() {
        "Control" => "ctrlKey",
        "Shift" => "shiftKey",
        "Alt" => "altKey",
        "Meta" => "metaKey",
        _ => return Ok(Value::FALSE),
    };
    let value = get_prop_named(vm, host, this, field)?;
    Ok(bool_val(to_bool(vm, value)))
}

event_ctor_fn!(custom_event_ctor, "CustomEvent", |vm, host, init, obj| {
    field_val!(vm, host, init, obj, "detail", Value::NULL);
});
event_ctor_fn!(ui_event_ctor, "UIEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
});
event_ctor_fn!(mouse_event_ctor, "MouseEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_num!(vm, host, init, obj, "screenX", 0.0);
    field_num!(vm, host, init, obj, "screenY", 0.0);
    field_num!(vm, host, init, obj, "clientX", 0.0);
    field_num!(vm, host, init, obj, "clientY", 0.0);
    field_num!(vm, host, init, obj, "pageX", 0.0);
    field_num!(vm, host, init, obj, "pageY", 0.0);
    field_num!(vm, host, init, obj, "offsetX", 0.0);
    field_num!(vm, host, init, obj, "offsetY", 0.0);
    field_num!(vm, host, init, obj, "x", 0.0);
    field_num!(vm, host, init, obj, "y", 0.0);
    field_num!(vm, host, init, obj, "button", 0.0);
    field_num!(vm, host, init, obj, "buttons", 0.0);
    field_num!(vm, host, init, obj, "movementX", 0.0);
    field_num!(vm, host, init, obj, "movementY", 0.0);
    field_val!(vm, host, init, obj, "relatedTarget", Value::NULL);
    field_bool!(vm, host, init, obj, "ctrlKey", false);
    field_bool!(vm, host, init, obj, "shiftKey", false);
    field_bool!(vm, host, init, obj, "altKey", false);
    field_bool!(vm, host, init, obj, "metaKey", false);
});
event_ctor_fn!(wheel_event_ctor, "WheelEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_num!(vm, host, init, obj, "screenX", 0.0);
    field_num!(vm, host, init, obj, "screenY", 0.0);
    field_num!(vm, host, init, obj, "clientX", 0.0);
    field_num!(vm, host, init, obj, "clientY", 0.0);
    field_num!(vm, host, init, obj, "pageX", 0.0);
    field_num!(vm, host, init, obj, "pageY", 0.0);
    field_num!(vm, host, init, obj, "button", 0.0);
    field_num!(vm, host, init, obj, "buttons", 0.0);
    field_val!(vm, host, init, obj, "relatedTarget", Value::NULL);
    field_bool!(vm, host, init, obj, "ctrlKey", false);
    field_bool!(vm, host, init, obj, "shiftKey", false);
    field_bool!(vm, host, init, obj, "altKey", false);
    field_bool!(vm, host, init, obj, "metaKey", false);
    field_num!(vm, host, init, obj, "deltaX", 0.0);
    field_num!(vm, host, init, obj, "deltaY", 0.0);
    field_num!(vm, host, init, obj, "deltaZ", 0.0);
    field_num!(vm, host, init, obj, "deltaMode", 0.0);
});
event_ctor_fn!(drag_event_ctor, "DragEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_num!(vm, host, init, obj, "screenX", 0.0);
    field_num!(vm, host, init, obj, "screenY", 0.0);
    field_num!(vm, host, init, obj, "clientX", 0.0);
    field_num!(vm, host, init, obj, "clientY", 0.0);
    field_num!(vm, host, init, obj, "pageX", 0.0);
    field_num!(vm, host, init, obj, "pageY", 0.0);
    field_num!(vm, host, init, obj, "button", 0.0);
    field_num!(vm, host, init, obj, "buttons", 0.0);
    field_val!(vm, host, init, obj, "relatedTarget", Value::NULL);
    field_bool!(vm, host, init, obj, "ctrlKey", false);
    field_bool!(vm, host, init, obj, "shiftKey", false);
    field_bool!(vm, host, init, obj, "altKey", false);
    field_bool!(vm, host, init, obj, "metaKey", false);
    field_val!(vm, host, init, obj, "dataTransfer", Value::NULL);
});
event_ctor_fn!(pointer_event_ctor, "PointerEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_num!(vm, host, init, obj, "screenX", 0.0);
    field_num!(vm, host, init, obj, "screenY", 0.0);
    field_num!(vm, host, init, obj, "clientX", 0.0);
    field_num!(vm, host, init, obj, "clientY", 0.0);
    field_num!(vm, host, init, obj, "pageX", 0.0);
    field_num!(vm, host, init, obj, "pageY", 0.0);
    field_num!(vm, host, init, obj, "button", 0.0);
    field_num!(vm, host, init, obj, "buttons", 0.0);
    field_val!(vm, host, init, obj, "relatedTarget", Value::NULL);
    field_bool!(vm, host, init, obj, "ctrlKey", false);
    field_bool!(vm, host, init, obj, "shiftKey", false);
    field_bool!(vm, host, init, obj, "altKey", false);
    field_bool!(vm, host, init, obj, "metaKey", false);
    field_num!(vm, host, init, obj, "pointerId", 0.0);
    field_str!(vm, host, init, obj, "pointerType", "");
    field_bool!(vm, host, init, obj, "isPrimary", false);
    field_num!(vm, host, init, obj, "width", 1.0);
    field_num!(vm, host, init, obj, "height", 1.0);
    field_num!(vm, host, init, obj, "pressure", 0.0);
    field_num!(vm, host, init, obj, "tangentialPressure", 0.0);
    field_num!(vm, host, init, obj, "tiltX", 0.0);
    field_num!(vm, host, init, obj, "tiltY", 0.0);
    field_num!(vm, host, init, obj, "twist", 0.0);
});
event_ctor_fn!(
    keyboard_event_ctor,
    "KeyboardEvent",
    |vm, host, init, obj| {
        init_ui_event_fields(vm, host, init, obj)?;
        field_str!(vm, host, init, obj, "key", "");
        field_str!(vm, host, init, obj, "code", "");
        field_num!(vm, host, init, obj, "keyCode", 0.0);
        field_num!(vm, host, init, obj, "which", 0.0);
        field_num!(vm, host, init, obj, "charCode", 0.0);
        field_bool!(vm, host, init, obj, "ctrlKey", false);
        field_bool!(vm, host, init, obj, "shiftKey", false);
        field_bool!(vm, host, init, obj, "altKey", false);
        field_bool!(vm, host, init, obj, "metaKey", false);
        field_bool!(vm, host, init, obj, "repeat", false);
        field_bool!(vm, host, init, obj, "isComposing", false);
        field_num!(vm, host, init, obj, "location", 0.0);
    }
);
event_ctor_fn!(focus_event_ctor, "FocusEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_val!(vm, host, init, obj, "relatedTarget", Value::NULL);
});
event_ctor_fn!(input_event_ctor, "InputEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_val!(vm, host, init, obj, "data", Value::NULL);
    field_str!(vm, host, init, obj, "inputType", "");
    field_bool!(vm, host, init, obj, "isComposing", false);
});
event_ctor_fn!(touch_event_ctor, "TouchEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_val!(vm, host, init, obj, "touches", Value::NULL);
    field_val!(vm, host, init, obj, "targetTouches", Value::NULL);
    field_val!(vm, host, init, obj, "changedTouches", Value::NULL);
    field_bool!(vm, host, init, obj, "ctrlKey", false);
    field_bool!(vm, host, init, obj, "shiftKey", false);
    field_bool!(vm, host, init, obj, "altKey", false);
    field_bool!(vm, host, init, obj, "metaKey", false);
});
event_ctor_fn!(
    composition_event_ctor,
    "CompositionEvent",
    |vm, host, init, obj| {
        init_ui_event_fields(vm, host, init, obj)?;
        field_str!(vm, host, init, obj, "data", "");
    }
);
event_ctor_fn!(text_event_ctor, "TextEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_str!(vm, host, init, obj, "data", "");
});
event_ctor_fn!(gamepad_event_ctor, "GamepadEvent", |vm, host, init, obj| {
    field_val!(vm, host, init, obj, "gamepad", Value::NULL);
});
event_ctor_fn!(
    animation_event_ctor,
    "AnimationEvent",
    |vm, host, init, obj| {
        field_str!(vm, host, init, obj, "animationName", "");
        field_num!(vm, host, init, obj, "elapsedTime", 0.0);
        field_str!(vm, host, init, obj, "pseudoElement", "");
    }
);
event_ctor_fn!(
    transition_event_ctor,
    "TransitionEvent",
    |vm, host, init, obj| {
        field_str!(vm, host, init, obj, "propertyName", "");
        field_num!(vm, host, init, obj, "elapsedTime", 0.0);
        field_str!(vm, host, init, obj, "pseudoElement", "");
    }
);
event_ctor_fn!(error_event_ctor, "ErrorEvent", |vm, host, init, obj| {
    field_str!(vm, host, init, obj, "message", "");
    field_str!(vm, host, init, obj, "filename", "");
    field_num!(vm, host, init, obj, "lineno", 0.0);
    field_num!(vm, host, init, obj, "colno", 0.0);
    field_val!(vm, host, init, obj, "error", Value::NULL);
});
event_ctor_fn!(
    progress_event_ctor,
    "ProgressEvent",
    |vm, host, init, obj| {
        field_bool!(vm, host, init, obj, "lengthComputable", false);
        field_num!(vm, host, init, obj, "loaded", 0.0);
        field_num!(vm, host, init, obj, "total", 0.0);
    }
);
event_ctor_fn!(
    pop_state_event_ctor,
    "PopStateEvent",
    |vm, host, init, obj| {
        field_val!(vm, host, init, obj, "state", Value::NULL);
    }
);
event_ctor_fn!(
    hash_change_event_ctor,
    "HashChangeEvent",
    |vm, host, init, obj| {
        field_str!(vm, host, init, obj, "oldURL", "");
        field_str!(vm, host, init, obj, "newURL", "");
    }
);
event_ctor_fn!(message_event_ctor, "MessageEvent", |vm, host, init, obj| {
    field_val!(vm, host, init, obj, "data", Value::NULL);
    field_str!(vm, host, init, obj, "origin", "");
    field_str!(vm, host, init, obj, "lastEventId", "");
    field_val!(vm, host, init, obj, "source", Value::NULL);
    field_val!(vm, host, init, obj, "ports", Value::NULL);
});
event_ctor_fn!(storage_event_ctor, "StorageEvent", |vm, host, init, obj| {
    field_val!(vm, host, init, obj, "key", Value::NULL);
    field_val!(vm, host, init, obj, "oldValue", Value::NULL);
    field_val!(vm, host, init, obj, "newValue", Value::NULL);
    field_str!(vm, host, init, obj, "url", "");
    field_val!(vm, host, init, obj, "storageArea", Value::NULL);
});
event_ctor_fn!(
    page_transition_event_ctor,
    "PageTransitionEvent",
    |vm, host, init, obj| {
        field_bool!(vm, host, init, obj, "persisted", false);
    }
);
event_ctor_fn!(
    promise_rejection_event_ctor,
    "PromiseRejectionEvent",
    |vm, host, init, obj| {
        field_val!(vm, host, init, obj, "promise", Value::NULL);
        field_val!(vm, host, init, obj, "reason", Value::UNDEFINED);
    }
);
event_ctor_fn!(
    clipboard_event_ctor,
    "ClipboardEvent",
    |vm, host, init, obj| {
        field_val!(vm, host, init, obj, "clipboardData", Value::NULL);
    }
);
event_ctor_fn!(
    before_unload_event_ctor,
    "BeforeUnloadEvent",
    |_vm, _host, _init, _obj| {}
);
event_ctor_fn!(
    media_query_list_event_ctor,
    "MediaQueryListEvent",
    |vm, host, init, obj| {
        field_str!(vm, host, init, obj, "media", "");
        field_bool!(vm, host, init, obj, "matches", false);
    }
);
event_ctor_fn!(submit_event_ctor, "SubmitEvent", |vm, host, init, obj| {
    field_val!(vm, host, init, obj, "submitter", Value::NULL);
});

fn event_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event_type = if args.is_empty() {
        String::new()
    } else {
        value_to_string(vm, host, arg(args, 0))?
    };
    let init = arg(args, 1);
    let bubbles = init_bool(vm, host, init, "bubbles", false)?;
    let cancelable = init_bool(vm, host, init, "cancelable", false)?;
    let composed = init_bool(vm, host, init, "composed", false)?;
    let obj = new_event_base(vm, host, "Event", &event_type, bubbles, cancelable)?;
    if composed {
        define_prop(vm, host, obj, "composed", Value::TRUE);
    }
    Ok(Value::from_object(obj))
}

fn install_event_class(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    parent_proto: Option<ObjectId>,
    ctor: NativeFnPtr,
) -> ObjectId {
    let proto = make_proto(vm, parent_proto);
    install_ctor(vm, host, name, proto, ctor);
    proto
}

fn install_events(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let event_proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.event = Some(event_proto));
    let event_ctor_id = install_ctor(vm, host, "Event", event_proto, event_ctor);
    install_method(
        vm,
        host,
        event_proto,
        "preventDefault",
        event_prevent_default,
    );
    install_method(
        vm,
        host,
        event_proto,
        "stopPropagation",
        event_stop_propagation,
    );
    install_method(
        vm,
        host,
        event_proto,
        "stopImmediatePropagation",
        event_stop_immediate_propagation,
    );
    install_method(vm, host, event_proto, "composedPath", event_composed_path);
    install_method(vm, host, event_proto, "initEvent", event_init_event);
    install_accessor(
        vm,
        host,
        event_proto,
        "cancelBubble",
        Some(event_cancel_bubble_getter),
        Some(event_cancel_bubble_setter),
    );
    install_accessor(
        vm,
        host,
        event_proto,
        "returnValue",
        Some(event_return_value_getter),
        Some(event_return_value_setter),
    );
    for (name, value) in [
        ("NONE", 0),
        ("CAPTURING_PHASE", 1),
        ("AT_TARGET", 2),
        ("BUBBLING_PHASE", 3),
    ] {
        install_data(
            vm,
            host,
            event_ctor_id,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            event_proto,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }

    let custom_proto = install_event_class(
        vm,
        host,
        "CustomEvent",
        Some(event_proto),
        custom_event_ctor,
    );
    install_method(
        vm,
        host,
        custom_proto,
        "initCustomEvent",
        custom_event_init_custom_event,
    );
    with_state_mut(|s| s.protos.custom_event = Some(custom_proto));

    let ui_proto = install_event_class(vm, host, "UIEvent", Some(event_proto), ui_event_ctor);
    install_method(vm, host, ui_proto, "initUIEvent", ui_event_init_ui_event);
    with_state_mut(|s| s.protos.ui_event = Some(ui_proto));

    let mouse_proto = install_event_class(vm, host, "MouseEvent", Some(ui_proto), mouse_event_ctor);
    install_method(
        vm,
        host,
        mouse_proto,
        "getModifierState",
        mouse_get_modifier_state,
    );
    install_method(
        vm,
        host,
        mouse_proto,
        "initMouseEvent",
        mouse_event_init_mouse_event,
    );
    with_state_mut(|s| s.protos.mouse_event = Some(mouse_proto));

    let keyboard_proto = install_event_class(
        vm,
        host,
        "KeyboardEvent",
        Some(ui_proto),
        keyboard_event_ctor,
    );
    install_method(
        vm,
        host,
        keyboard_proto,
        "getModifierState",
        keyboard_get_modifier_state,
    );
    install_method(
        vm,
        host,
        keyboard_proto,
        "initKeyboardEvent",
        keyboard_event_init_keyboard_event,
    );
    with_state_mut(|s| s.protos.keyboard_event = Some(keyboard_proto));

    let focus_proto = install_event_class(vm, host, "FocusEvent", Some(ui_proto), focus_event_ctor);
    with_state_mut(|s| s.protos.focus_event = Some(focus_proto));

    let input_proto = install_event_class(vm, host, "InputEvent", Some(ui_proto), input_event_ctor);
    with_state_mut(|s| s.protos.input_event = Some(input_proto));

    let pointer_proto = install_event_class(
        vm,
        host,
        "PointerEvent",
        Some(mouse_proto),
        pointer_event_ctor,
    );
    install_method(
        vm,
        host,
        pointer_proto,
        "getModifierState",
        mouse_get_modifier_state,
    );
    with_state_mut(|s| s.protos.pointer_event = Some(pointer_proto));

    install_event_class(vm, host, "WheelEvent", Some(mouse_proto), wheel_event_ctor);
    install_event_class(vm, host, "DragEvent", Some(mouse_proto), drag_event_ctor);
    install_event_class(vm, host, "TouchEvent", Some(ui_proto), touch_event_ctor);
    install_event_class(
        vm,
        host,
        "CompositionEvent",
        Some(ui_proto),
        composition_event_ctor,
    );
    install_event_class(vm, host, "TextEvent", Some(ui_proto), text_event_ctor);
    install_event_class(
        vm,
        host,
        "AnimationEvent",
        Some(event_proto),
        animation_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "TransitionEvent",
        Some(event_proto),
        transition_event_ctor,
    );
    install_event_class(vm, host, "ErrorEvent", Some(event_proto), error_event_ctor);
    install_event_class(
        vm,
        host,
        "ProgressEvent",
        Some(event_proto),
        progress_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "PopStateEvent",
        Some(event_proto),
        pop_state_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "HashChangeEvent",
        Some(event_proto),
        hash_change_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "MessageEvent",
        Some(event_proto),
        message_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "StorageEvent",
        Some(event_proto),
        storage_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "PageTransitionEvent",
        Some(event_proto),
        page_transition_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "PromiseRejectionEvent",
        Some(event_proto),
        promise_rejection_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "ClipboardEvent",
        Some(event_proto),
        clipboard_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "BeforeUnloadEvent",
        Some(event_proto),
        before_unload_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "MediaQueryListEvent",
        Some(event_proto),
        media_query_list_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "SubmitEvent",
        Some(event_proto),
        submit_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "GamepadEvent",
        Some(event_proto),
        gamepad_event_ctor,
    );
    for (proto, tag) in [
        (event_proto, "Event"),
        (custom_proto, "CustomEvent"),
        (ui_proto, "UIEvent"),
        (mouse_proto, "MouseEvent"),
        (keyboard_proto, "KeyboardEvent"),
        (focus_proto, "FocusEvent"),
        (input_proto, "InputEvent"),
        (pointer_proto, "PointerEvent"),
    ] {
        let tag_val = str_value(vm, tag);
        install_symbol_data(vm, host, proto, "toStringTag", tag_val);
    }
    for (ctor_name, tag) in [
        ("ErrorEvent", "ErrorEvent"),
        ("MessageEvent", "MessageEvent"),
        ("WheelEvent", "WheelEvent"),
        ("DragEvent", "DragEvent"),
        ("TouchEvent", "TouchEvent"),
        ("CompositionEvent", "CompositionEvent"),
        ("TextEvent", "TextEvent"),
        ("AnimationEvent", "AnimationEvent"),
        ("TransitionEvent", "TransitionEvent"),
        ("ProgressEvent", "ProgressEvent"),
        ("PopStateEvent", "PopStateEvent"),
        ("HashChangeEvent", "HashChangeEvent"),
        ("StorageEvent", "StorageEvent"),
        ("PageTransitionEvent", "PageTransitionEvent"),
        ("PromiseRejectionEvent", "PromiseRejectionEvent"),
        ("ClipboardEvent", "ClipboardEvent"),
        ("BeforeUnloadEvent", "BeforeUnloadEvent"),
        ("MediaQueryListEvent", "MediaQueryListEvent"),
        ("SubmitEvent", "SubmitEvent"),
        ("GamepadEvent", "GamepadEvent"),
    ] {
        if let Some(proto) = proto_of_global(vm, host, ctor_name).ok().flatten() {
            let tag_val = str_value(vm, tag);
            install_symbol_data(vm, host, proto, "toStringTag", tag_val);
        }
    }
    install_platform_event_overrides(vm, host);
}

fn compile_event_handler(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, body: &str) -> Option<Value> {
    let source = format!("(function(event){{{body}}})");
    vm.eval_source(&source, host).ok()
}

macro_rules! body_window_handler_pair {
    ($get:ident, $set:ident, $event:literal, $attr:literal) => {
        fn $get(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            if let Some(node) = WaveWindState::unwrap_node(vm, this) {
                let existing = with_state(|s| s.events.get_inline_handler(TargetKey::Window, atom));
                if existing.is_nullish()
                    && let Some(body) = node_attr(node, $attr)
                    && let Some(func) = compile_event_handler(vm, host, &body)
                {
                    with_state_mut(|s| s.events.set_inline_handler(TargetKey::Window, atom, func));
                }
            }
            Ok(with_state(|s| {
                s.events.get_inline_handler(TargetKey::Window, atom)
            }))
        }
        fn $set(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            let value = arg(args, 0);
            let handler = if is_callable(vm, value) {
                value
            } else {
                Value::NULL
            };
            with_state_mut(|s| {
                s.events
                    .set_inline_handler(TargetKey::Window, atom, handler)
            });
            Ok(Value::UNDEFINED)
        }
    };
}

body_window_handler_pair!(body_onblur_get, body_onblur_set, "blur", "onblur");
body_window_handler_pair!(body_onerror_get, body_onerror_set, "error", "onerror");
body_window_handler_pair!(body_onfocus_get, body_onfocus_set, "focus", "onfocus");
body_window_handler_pair!(body_onload_get, body_onload_set, "load", "onload");
body_window_handler_pair!(body_onscroll_get, body_onscroll_set, "scroll", "onscroll");
body_window_handler_pair!(body_onresize_get, body_onresize_set, "resize", "onresize");

fn document_create_event_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let interface = arg_string(vm, host, args, 0)?;
    let kind = if interface.is_empty() {
        "Event".to_owned()
    } else {
        interface
    };
    let event = create_event_obj(vm, host, &kind, "", false, false);
    if let Some(obj) = event.as_object() {
        let _ = set_prop_named(vm, host, event, "isTrusted", Value::FALSE);
        let _ = set_hidden(vm, host, obj, "__ks_initialized", Value::FALSE);
    }
    Ok(event)
}

fn perform_click_on_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    if node_has_attr(node, "disabled") {
        return;
    }
    let event = create_event_obj(vm, host, "MouseEvent", "click", true, true);
    if event.is_object() {
        let _ = set_prop_named(vm, host, event, "detail", Value::from_i32(1));
        let _ = set_prop_named(vm, host, event, "isTrusted", Value::FALSE);
    }
    let target_val = wrap_node_value(vm, node);
    let _ = dispatch_event_core(vm, host, TargetKey::Node(node), target_val, event);
}

fn element_click_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    perform_click_on_node(vm, host, node);
    Ok(Value::UNDEFINED)
}

fn template_content_get_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    let content = with_state_mut(|s| {
        let frag = match s.page.template_content(node) {
            Some(frag) => frag,
            None => {
                let frag = s.page.create_document_fragment();
                s.page.doc.set_template_contents(node, Some(frag));
                frag
            }
        };
        s.page.fragments.insert(frag);
        frag
    });
    Ok(wrap_node_value(vm, content))
}

fn handler_event_name_for_attr(attr: &str) -> Option<&'static str> {
    match attr {
        "onblur" => Some("blur"),
        "onerror" => Some("error"),
        "onfocus" => Some("focus"),
        "onload" => Some("load"),
        "onscroll" => Some("scroll"),
        "onresize" => Some("resize"),
        _ => None,
    }
}

fn element_set_attribute_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let original = registry_get(vm, host, "origSetAttribute")?;
    let result = vm.call_value(original, this, args, host)?;
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        let attr = arg_string(vm, host, args, 0)?.to_ascii_lowercase();
        let tag = node_tag_lower(node);
        if tag == "body" || tag == "frameset" {
            if let Some(event_name) = handler_event_name_for_attr(&attr)
                && let Some(body) = node_attr(node, &attr)
                && let Some(func) = compile_event_handler(vm, host, &body)
            {
                let atom = vm.intern(event_name);
                with_state_mut(|s| s.events.set_inline_handler(TargetKey::Window, atom, func));
            }
        } else if let Some(event_name) = attr.strip_prefix("on").filter(|name| !name.is_empty())
            && let Some(body) = node_attr(node, &attr)
            && let Some(func) = compile_event_handler(vm, host, &body)
        {
            let atom = vm.intern(event_name);
            with_state_mut(|s| {
                s.events
                    .set_inline_handler(TargetKey::Node(node), atom, func)
            });
        }
    }
    Ok(result)
}

fn et_add_event_listener_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(key) = target_key_for_value(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let event_type = arg_string(vm, host, args, 0)?;
    let callback = arg(args, 1);
    if callback.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    if !callback.is_object() && !is_callable(vm, callback) {
        return Ok(Value::UNDEFINED);
    }
    let options = arg(args, 2);
    let (capture, once, passive, signal) = if options.is_object() {
        (
            get_prop_bool(vm, host, options, "capture"),
            get_prop_bool(vm, host, options, "once"),
            get_prop_bool(vm, host, options, "passive"),
            get_prop_named(vm, host, options, "signal").unwrap_or(Value::UNDEFINED),
        )
    } else {
        (to_bool(vm, options), false, false, Value::UNDEFINED)
    };
    if signal.is_object() && get_prop_bool(vm, host, signal, "aborted") {
        return Ok(Value::UNDEFINED);
    }
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events
            .add_listener(key, atom, &event_type, callback, capture, once, passive);
    });
    Ok(Value::UNDEFINED)
}

fn et_remove_event_listener_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(key) = target_key_for_value(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let event_type = arg_string(vm, host, args, 0)?;
    let callback = arg(args, 1);
    let options = arg(args, 2);
    let capture = if options.is_object() {
        get_prop_bool(vm, host, options, "capture")
    } else {
        to_bool(vm, options)
    };
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events.remove_listener(key, atom, callback, capture);
    });
    Ok(Value::UNDEFINED)
}

fn run_node_pre_remove(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, removed: NodeId) {
    node_iterator_pre_remove(vm, host, removed);
    range_live_pre_remove(vm, host, removed);
}

fn call_original_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    key: &str,
) -> Result<Value, JsError> {
    let original = registry_get(vm, host, key)?;
    vm.call_value(original, this, args, host)
}

fn node_old_place(node: NodeId) -> Option<(NodeId, usize)> {
    with_state(|s| {
        let parent = s.page.parent_node(node)?;
        let index = node_child_index(&s.page, parent, node);
        Some((parent, index))
    })
}

fn node_insert_validate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    child: NodeId,
) -> Result<(), JsError> {
    let (parent_ty, child_ty, cycle) = with_state(|s| {
        (
            s.page.node_type(parent),
            s.page.node_type(child),
            child == parent || s.page.contains(child, parent),
        )
    });
    if !matches!(parent_ty, 1 | 9 | 11) || child_ty == 2 || child_ty == 9 {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "The node cannot be inserted into this parent.",
        ));
    }
    if child_ty == 10 && parent_ty != 9 {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "A doctype can only be a child of a Document.",
        ));
    }
    if cycle {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Cannot insert an ancestor into a descendant.",
        ));
    }
    Ok(())
}

fn node_apply_insert_updates(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: Option<NodeId>,
    child: Option<NodeId>,
    fragment_children: Option<Vec<NodeId>>,
) {
    let Some(parent) = parent else {
        return;
    };
    if let Some(kids) = fragment_children {
        for kid in kids {
            if with_state(|s| s.page.parent_node(kid) == Some(parent)) {
                let index = with_state(|s| node_child_index(&s.page, parent, kid));
                range_live_insert_node(vm, host, parent, index);
            }
        }
        return;
    }
    let Some(child) = child else {
        return;
    };
    if with_state(|s| s.page.parent_node(child) == Some(parent)) {
        let index = with_state(|s| node_child_index(&s.page, parent, child));
        range_live_insert_node(vm, host, parent, index);
    }
}

fn node_fragment_children(child: Option<NodeId>) -> Option<Vec<NodeId>> {
    let child = child?;
    with_state(|s| s.page.is_fragment(child).then(|| s.page.child_nodes(child)))
}

fn node_remove_child_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = WaveWindState::unwrap_node(vm, this);
    let child = WaveWindState::unwrap_node(vm, arg(args, 0));
    let old = match (parent, child) {
        (Some(p), Some(c)) if with_state(|s| s.page.parent_node(c) == Some(p)) => {
            let index = with_state(|s| node_child_index(&s.page, p, c));
            Some((p, index))
        }
        _ => None,
    };
    if let (Some(c), Some(_)) = (child, old) {
        node_iterator_pre_remove(vm, host, c);
    }
    let result = call_original_method(vm, host, this, args, "origRemoveChild")?;
    if let (Some(c), Some((p, index))) = (child, old) {
        range_live_remove_node(vm, host, c, p, index);
    }
    Ok(result)
}

fn node_append_child_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = WaveWindState::unwrap_node(vm, this);
    let child = WaveWindState::unwrap_node(vm, arg(args, 0));
    if let (Some(p), Some(c)) = (target, child) {
        node_insert_validate(vm, host, p, c)?;
    }
    let old = child.and_then(node_old_place);
    let fragment_children = node_fragment_children(child);
    if let (Some(c), Some(_)) = (child, old) {
        node_iterator_pre_remove(vm, host, c);
    }
    let result = call_original_method(vm, host, this, args, "origAppendChild")?;
    if let (Some(c), Some((p, index))) = (child, old) {
        range_live_remove_node(vm, host, c, p, index);
    }
    node_apply_insert_updates(vm, host, target, child, fragment_children);
    Ok(result)
}

fn node_insert_before_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = WaveWindState::unwrap_node(vm, this);
    let child = WaveWindState::unwrap_node(vm, arg(args, 0));
    let ref_val = arg(args, 1);
    let reference = if ref_val.is_nullish() {
        None
    } else {
        match WaveWindState::unwrap_node(vm, ref_val) {
            Some(r) => Some(r),
            None => return call_original_method(vm, host, this, args, "origInsertBefore"),
        }
    };
    if let (Some(p), Some(c)) = (target, child) {
        if reference == Some(c) {
            return call_original_method(vm, host, this, args, "origInsertBefore");
        }
        node_insert_validate(vm, host, p, c)?;
        if let Some(r) = reference
            && with_state(|s| s.page.parent_node(r) != Some(p))
        {
            return Err(throw_dom_exception(
                vm,
                host,
                "NotFoundError",
                "The reference node is not a child of this parent.",
            ));
        }
    }
    let old = child.and_then(node_old_place);
    let fragment_children = node_fragment_children(child);
    if let (Some(c), Some(_)) = (child, old) {
        node_iterator_pre_remove(vm, host, c);
    }
    let result = call_original_method(vm, host, this, args, "origInsertBefore")?;
    if let (Some(c), Some((p, index))) = (child, old) {
        range_live_remove_node(vm, host, c, p, index);
    }
    node_apply_insert_updates(vm, host, target, child, fragment_children);
    Ok(result)
}

fn node_replace_child_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = WaveWindState::unwrap_node(vm, this);
    let new_child = WaveWindState::unwrap_node(vm, arg(args, 0));
    let old_child = WaveWindState::unwrap_node(vm, arg(args, 1));
    if let (Some(p), Some(n), Some(o)) = (target, new_child, old_child) {
        if with_state(|s| s.page.parent_node(o) != Some(p)) {
            return call_original_method(vm, host, this, args, "origReplaceChild");
        }
        if n == o {
            let old_index = with_state(|s| node_child_index(&s.page, p, o));
            range_live_remove_node(vm, host, o, p, old_index);
            range_live_insert_node(vm, host, p, old_index);
            return Ok(arg(args, 1));
        }
        node_insert_validate(vm, host, p, n)?;
        let old_o = node_old_place(o);
        let old_n = node_old_place(n);
        if old_o.is_some() {
            node_iterator_pre_remove(vm, host, o);
        }
        if old_n.is_some() {
            node_iterator_pre_remove(vm, host, n);
        }
        let result = call_original_method(vm, host, this, args, "origReplaceChild")?;
        if let Some((op, oi)) = old_o {
            range_live_remove_node(vm, host, o, op, oi);
        }
        if let Some((np, ni)) = old_n {
            range_live_remove_node(vm, host, n, np, ni);
        }
        if with_state(|s| s.page.parent_node(n)) == Some(p) {
            let index = with_state(|s| node_child_index(&s.page, p, n));
            range_live_insert_node(vm, host, p, index);
        }
        return Ok(result);
    }
    call_original_method(vm, host, this, args, "origReplaceChild")
}

fn element_remove_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(node) = WaveWindState::unwrap_node(vm, this)
        && with_state(|s| s.page.parent_node(node).is_some())
    {
        run_node_pre_remove(vm, host, node);
    }
    call_original_method(vm, host, this, args, "origElementRemove")
}

fn range_live_normalize_merge(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    prev: NodeId,
    prev_len: usize,
    child: NodeId,
    parent: NodeId,
    child_index: usize,
) {
    let Ok(ranges_val) = registry_get(vm, host, "liveRanges") else {
        return;
    };
    if !ranges_val.is_object() {
        return;
    }
    let len = array_len(vm, host, ranges_val);
    for i in 0..len {
        let Ok(range_val) = get_element(vm, host, ranges_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(range_obj) = range_val.as_object() else {
            continue;
        };
        let Ok((sc, so, ec, eo)) = range_bounds(vm, host, range_obj) else {
            continue;
        };
        let mut start = (sc, so);
        let mut end = (ec, eo);
        if matches!(sc, RangeNode::Node(n) if n == child) {
            start = (RangeNode::Node(prev), prev_len + so);
        } else if matches!(sc, RangeNode::Node(n) if n == parent) && so == child_index {
            start = (RangeNode::Node(prev), prev_len);
        }
        if matches!(ec, RangeNode::Node(n) if n == child) {
            end = (RangeNode::Node(prev), prev_len + eo);
        } else if matches!(ec, RangeNode::Node(n) if n == parent) && eo == child_index {
            end = (RangeNode::Node(prev), prev_len);
        }
        let _ = set_hidden_range_node(vm, host, range_obj, "__ks_start_container", start.0);
        let _ = set_hidden(
            vm,
            host,
            range_obj,
            "__ks_start_offset",
            Value::from_u32(start.1 as u32),
        );
        let _ = set_hidden_range_node(vm, host, range_obj, "__ks_end_container", end.0);
        let _ = set_hidden(
            vm,
            host,
            range_obj,
            "__ks_end_offset",
            Value::from_u32(end.1 as u32),
        );
    }
}

fn normalize_subtree_ranges(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let children = with_state(|s| s.page.child_nodes(node));
    let mut prev_text: Option<NodeId> = None;
    for child in children {
        let ty = with_state(|s| s.page.node_type(child));
        if ty == 3 {
            let data = with_state(|s| s.page.data(child).map(str::to_owned).unwrap_or_default());
            if data.is_empty() {
                run_node_pre_remove(vm, host, child);
                let prev = with_state(|s| s.page.prev_sibling(child));
                let next = with_state(|s| s.page.next_sibling(child));
                with_state_mut(|s| {
                    s.page.remove_child(node, child);
                });
                crate::observers::notify_child_list(node, &[], &[child], prev, next);
                continue;
            }
            if let Some(prev) = prev_text {
                let prev_len =
                    with_state(|s| s.page.data(prev).map(|d| d.chars().count()).unwrap_or(0));
                let prev_old = with_state(|s| s.page.data(prev).map(str::to_owned));
                let combined = with_state(|s| {
                    let mut out = s.page.data(prev).unwrap_or("").to_owned();
                    out.push_str(&data);
                    out
                });
                with_state_mut(|s| {
                    s.page.set_data(prev, &combined);
                });
                crate::observers::notify_character_data(prev, prev_old);
                let child_index = with_state(|s| node_child_index(&s.page, node, child));
                range_live_normalize_merge(vm, host, prev, prev_len, child, node, child_index);
                run_node_pre_remove(vm, host, child);
                let prev_sib = with_state(|s| s.page.prev_sibling(child));
                let next_sib = with_state(|s| s.page.next_sibling(child));
                with_state_mut(|s| {
                    s.page.remove_child(node, child);
                });
                crate::observers::notify_child_list(node, &[], &[child], prev_sib, next_sib);
            } else {
                prev_text = Some(child);
            }
        } else {
            normalize_subtree_ranges(vm, host, child);
            prev_text = None;
        }
    }
}

fn node_normalize_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    normalize_subtree_ranges(vm, host, node);
    Ok(Value::UNDEFINED)
}

fn node_clone_node_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return call_original_method(vm, host, this, args, "origCloneNode");
    };
    if !with_state(|s| s.page.is_fragment(node)) {
        return call_original_method(vm, host, this, args, "origCloneNode");
    }
    let deep = to_bool(vm, arg(args, 0));
    let frag = with_state_mut(|s| s.page.create_document_fragment());
    if deep {
        let kids = with_state(|s| s.page.child_nodes(node));
        for k in kids {
            let child_val = wrap_node_value(vm, k);
            let cloned =
                call_original_method(vm, host, child_val, &[Value::TRUE], "origCloneNode")?;
            if let Some(cloned_node) = WaveWindState::unwrap_node(vm, cloned) {
                copy_range_clonable_shadow(vm, host, k, cloned_node);
                with_state_mut(|s| {
                    s.page.append_child(frag, cloned_node);
                });
            }
        }
    }
    Ok(wrap_node_value(vm, frag))
}

fn element_shadow_root_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    let shadow = with_state(|s| {
        let shadow = s.page.doc.element(node).and_then(|el| el.shadow_root())?;
        let open = s
            .page
            .doc
            .shadow_root_data(shadow)
            .map(|d| d.mode == wave_dom::ShadowRootMode::Open)
            .unwrap_or(false);
        if open { Some(shadow) } else { None }
    });
    Ok(match shadow {
        Some(shadow) => wrap_node_value(vm, shadow),
        None => Value::NULL,
    })
}

fn shadow_root_host_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    let host_node = with_state(|s| s.page.doc.shadow_root_data(node).map(|d| d.host));
    Ok(match host_node {
        Some(host_node) => wrap_node_value(vm, host_node),
        None => Value::NULL,
    })
}

fn element_attach_shadow_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let init = arg(args, 0);
    let clonable = if init.is_object() {
        get_prop_bool(vm, host, init, "clonable")
    } else {
        false
    };
    let result = call_original_method(vm, host, this, args, "origAttachShadow")?;
    if clonable && let Some(node) = WaveWindState::unwrap_node(vm, this) {
        mark_range_host_clonable(vm, host, node);
    }
    Ok(result)
}

fn iframe_content_window_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let win = call_original_method(vm, host, this, args, "origIframeContentWindowGetter")?;
    if win.is_object() {
        for name in [
            "Object",
            "Function",
            "Array",
            "TypeError",
            "Error",
            "RangeError",
            "ReferenceError",
            "SyntaxError",
            "EvalError",
            "URIError",
            "Promise",
            "Proxy",
            "Symbol",
            "Map",
            "Set",
            "WeakMap",
            "WeakSet",
            "Node",
            "Element",
            "HTMLElement",
            "Document",
            "DocumentFragment",
            "ShadowRoot",
            "Event",
            "EventTarget",
            "CustomEvent",
            "MouseEvent",
            "NodeFilter",
            "TreeWalker",
            "NodeIterator",
            "Range",
            "Selection",
            "eval",
        ] {
            if get_prop_named(vm, host, win, name)
                .map(|v| !v.is_undefined())
                .unwrap_or(false)
            {
                continue;
            }
            let value = get_global_prop(vm, host, name)?;
            if !value.is_undefined() {
                let _ = set_prop_named(vm, host, win, name, value);
            }
        }
    }
    Ok(win)
}

fn install_platform_event_overrides(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if let Some(event_target) = proto_of_global(vm, host, "EventTarget").ok().flatten() {
        install_method(
            vm,
            host,
            event_target,
            "dispatchEvent",
            dispatch_event_override,
        );
        install_method(
            vm,
            host,
            event_target,
            "addEventListener",
            et_add_event_listener_override,
        );
        install_method(
            vm,
            host,
            event_target,
            "removeEventListener",
            et_remove_event_listener_override,
        );
    }
    if let Some(element) = proto_of_global(vm, host, "Element").ok().flatten()
        && let Ok(original) = get_prop_named(vm, host, Value::from_object(element), "setAttribute")
    {
        let _ = registry_set(vm, host, "origSetAttribute", original);
        install_method(
            vm,
            host,
            element,
            "setAttribute",
            element_set_attribute_override,
        );
    }
    if let Some(node_proto) = proto_of_global(vm, host, "Node").ok().flatten() {
        for (key, name, wrapper) in [
            (
                "origRemoveChild",
                "removeChild",
                node_remove_child_override as NativeFnPtr,
            ),
            (
                "origAppendChild",
                "appendChild",
                node_append_child_override as NativeFnPtr,
            ),
            (
                "origInsertBefore",
                "insertBefore",
                node_insert_before_override as NativeFnPtr,
            ),
            (
                "origReplaceChild",
                "replaceChild",
                node_replace_child_override as NativeFnPtr,
            ),
        ] {
            if let Ok(original) = get_prop_named(vm, host, Value::from_object(node_proto), name) {
                let _ = registry_set(vm, host, key, original);
                install_method(vm, host, node_proto, name, wrapper);
            }
        }
        if let Ok(original) = get_prop_named(vm, host, Value::from_object(node_proto), "cloneNode")
        {
            let _ = registry_set(vm, host, "origCloneNode", original);
            install_method(vm, host, node_proto, "cloneNode", node_clone_node_override);
        }
        install_method(vm, host, node_proto, "normalize", node_normalize_override);
    }
    if let Some(element) = proto_of_global(vm, host, "Element").ok().flatten()
        && let Ok(original) = get_prop_named(vm, host, Value::from_object(element), "remove")
    {
        let _ = registry_set(vm, host, "origElementRemove", original);
        install_method(vm, host, element, "remove", element_remove_override);
    }
    if let Some(element) = proto_of_global(vm, host, "Element").ok().flatten() {
        install_accessor(
            vm,
            host,
            element,
            "shadowRoot",
            Some(element_shadow_root_getter),
            None,
        );
        if let Ok(original) = get_prop_named(vm, host, Value::from_object(element), "attachShadow")
        {
            let _ = registry_set(vm, host, "origAttachShadow", original);
            install_method(
                vm,
                host,
                element,
                "attachShadow",
                element_attach_shadow_override,
            );
        }
    }
    if let Some(shadow_root) = proto_of_global(vm, host, "ShadowRoot").ok().flatten() {
        install_accessor(
            vm,
            host,
            shadow_root,
            "host",
            Some(shadow_root_host_getter),
            None,
        );
    }
    if let Some(iframe_proto) = proto_of_global(vm, host, "HTMLIFrameElement")
        .ok()
        .flatten()
    {
        let key = str_value(vm, "contentWindow");
        if let Ok(Some(desc)) =
            get_own_property_desc(vm, host, Value::from_object(iframe_proto), key)
            && let Some(getter) = desc.get
        {
            let _ = registry_set(vm, host, "origIframeContentWindowGetter", getter);
            install_accessor(
                vm,
                host,
                iframe_proto,
                "contentWindow",
                Some(iframe_content_window_override),
                None,
            );
        }
    }
    if let Some(html_element) = proto_of_global(vm, host, "HTMLElement").ok().flatten() {
        install_method(vm, host, html_element, "click", element_click_native);
    }
    if let Some(document) = proto_of_global(vm, host, "Document").ok().flatten() {
        install_method(
            vm,
            host,
            document,
            "createEvent",
            document_create_event_override,
        );
        install_method(
            vm,
            host,
            document,
            "createNodeIterator",
            doc_create_node_iterator_override,
        );
    }
    if let Some(template) = proto_of_global(vm, host, "HTMLTemplateElement")
        .ok()
        .flatten()
    {
        install_accessor(
            vm,
            host,
            template,
            "content",
            Some(template_content_get_override),
            None,
        );
    }
    let html_element = proto_of_global(vm, host, "HTMLElement").ok().flatten();
    let frameset_proto = make_proto(vm, html_element);
    install_ctor(
        vm,
        host,
        "HTMLFrameSetElement",
        frameset_proto,
        illegal_constructor,
    );
    with_state_mut(|s| {
        s.protos
            .tag_protos
            .insert("frameset".to_owned(), frameset_proto);
    });
    let mut body_protos = vec![frameset_proto];
    if let Some(body_proto) = proto_of_global(vm, host, "HTMLBodyElement").ok().flatten() {
        body_protos.push(body_proto);
    }
    for proto in body_protos {
        for (name, get, set) in [
            (
                "onblur",
                body_onblur_get as NativeFnPtr,
                body_onblur_set as NativeFnPtr,
            ),
            (
                "onerror",
                body_onerror_get as NativeFnPtr,
                body_onerror_set as NativeFnPtr,
            ),
            (
                "onfocus",
                body_onfocus_get as NativeFnPtr,
                body_onfocus_set as NativeFnPtr,
            ),
            (
                "onload",
                body_onload_get as NativeFnPtr,
                body_onload_set as NativeFnPtr,
            ),
            (
                "onscroll",
                body_onscroll_get as NativeFnPtr,
                body_onscroll_set as NativeFnPtr,
            ),
            (
                "onresize",
                body_onresize_get as NativeFnPtr,
                body_onresize_set as NativeFnPtr,
            ),
        ] {
            install_accessor(vm, host, proto, name, Some(get), Some(set));
        }
    }
}

// ---------------------------------------------------------------------------
// Event dispatch (capture / at-target / bubble + activation behavior)
// ---------------------------------------------------------------------------

fn target_key_for_value(vm: &Vm, this: Value) -> Option<TargetKey> {
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        return Some(TargetKey::Node(node));
    }
    let id = this.as_object()?;
    if vm.global_object == Some(id) {
        return Some(TargetKey::Window);
    }
    Some(TargetKey::Object(id))
}

fn target_key_value(vm: &mut Vm, key: TargetKey) -> Value {
    match key {
        TargetKey::Window => global_object_value(vm),
        TargetKey::Node(node) => wrap_node_value(vm, node),
        TargetKey::Object(id) => Value::from_object(id),
    }
}

fn event_hidden_flag(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value, name: &str) -> bool {
    let Some(obj) = event.as_object() else {
        return false;
    };
    get_hidden(vm, host, obj, name)
        .map(|v| to_bool(vm, v))
        .unwrap_or(false)
}

fn event_stop_propagation_flag(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> bool {
    event_hidden_flag(vm, host, event, "__ks_stopPropagation")
}

fn event_stop_immediate_flag(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> bool {
    event_hidden_flag(vm, host, event, "__ks_stopImmediatePropagation")
}

fn event_kind_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> String {
    let Some(obj) = event.as_object() else {
        return String::new();
    };
    match get_hidden(vm, host, obj, "__ks_kind") {
        Ok(v) if v.is_string() => with_js_str(vm, v, |s| s.to_owned()),
        _ => String::new(),
    }
}

fn invoke_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    listener: Value,
    current: Value,
    event: Value,
) -> Result<Value, JsError> {
    if is_callable(vm, listener) {
        return vm.call_value(listener, current, &[event], host);
    }
    if listener.is_object() {
        let handler = get_prop_named(vm, host, listener, "handleEvent")?;
        if is_callable(vm, handler) {
            return vm.call_value(handler, listener, &[event], host);
        }
        return Err(type_error(
            "The event listener's handleEvent property is not callable",
        ));
    }
    Ok(Value::UNDEFINED)
}

fn invoke_window_onerror(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: Value,
    event: Value,
) -> Result<Value, JsError> {
    let message = get_prop_named(vm, host, event, "message").unwrap_or(Value::UNDEFINED);
    let filename = get_prop_named(vm, host, event, "filename").unwrap_or(Value::UNDEFINED);
    let lineno = get_prop_named(vm, host, event, "lineno").unwrap_or(Value::from_i32(0));
    let colno = get_prop_named(vm, host, event, "colno").unwrap_or(Value::from_i32(0));
    let error = get_prop_named(vm, host, event, "error").unwrap_or(Value::UNDEFINED);
    let global = global_object_value(vm);
    vm.call_value(
        handler,
        global,
        &[message, filename, lineno, colno, error],
        host,
    )
}

fn report_uncaught_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, thrown: Value, message: &str) {
    with_state_mut(|s| s.errors.push(message.to_owned()));
    let event = create_event_obj(vm, host, "ErrorEvent", "error", false, true);
    if let Some(obj) = event.as_object() {
        let message_val = str_value(vm, message);
        let _ = set_prop_named(vm, host, event, "message", message_val);
        let _ = set_prop_named(vm, host, event, "error", thrown);
        let _ = set_hidden(vm, host, obj, "__ks_initialized", Value::TRUE);
    }
    let _ = dispatch_window_event_value(vm, host, event);
}

fn dispatch_invoke_pass(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    key: TargetKey,
    event_type: &str,
    cat_bit: u32,
    capture_phase: bool,
    at_target: bool,
    current: Value,
    event_val: Value,
) -> (bool, Vec<Value>) {
    let atom = vm.intern(event_type);
    let listeners = with_state_mut(|s| {
        s.events
            .take_matching(key, atom, cat_bit, capture_phase, at_target)
    });
    let window_onerror = if key == TargetKey::Window && event_type == "error" {
        let handler = with_state(|s| s.events.get_inline_handler(TargetKey::Window, atom));
        if handler.is_object() {
            Some(handler)
        } else {
            None
        }
    } else {
        None
    };
    let mut stop = false;
    for &listener in &listeners {
        if event_stop_immediate_flag(vm, host, event_val) {
            stop = true;
            break;
        }
        let result = if window_onerror == Some(listener) {
            invoke_window_onerror(vm, host, listener, event_val)
        } else {
            invoke_event_listener(vm, host, listener, current, event_val)
        };
        if let Err(err) = result {
            if key == TargetKey::Window && event_type == "error" {
                with_state_mut(|s| s.errors.push(format!("{err:?}")));
            } else {
                let thrown = take_thrown_value(vm, &err).unwrap_or_else(|| error_value(vm, &err));
                let message =
                    value_to_string(vm, host, thrown).unwrap_or_else(|_| format!("{err:?}"));
                report_uncaught_error(vm, host, thrown, &message);
            }
        }
        if event_stop_immediate_flag(vm, host, event_val) {
            stop = true;
            break;
        }
    }
    (stop, listeners)
}

fn ensure_inline_handler_from_attr(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    key: TargetKey,
    event_type: &str,
) {
    let TargetKey::Node(node) = key else {
        return;
    };
    let atom = vm.intern(event_type);
    let existing = with_state(|s| s.events.get_inline_handler(key, atom));
    if !existing.is_nullish() {
        return;
    }
    let attr_name = format!("on{event_type}");
    let Some(body) = node_attr(node, &attr_name) else {
        return;
    };
    let Some(func) = compile_event_handler(vm, host, &body) else {
        return;
    };
    with_state_mut(|s| s.events.set_inline_handler(key, atom, func));
}

fn node_tag_lower(node: NodeId) -> String {
    with_state(|s| {
        s.page
            .local_name(node)
            .map(|n| n.to_string())
            .unwrap_or_default()
    })
}

fn node_has_attr(node: NodeId, name: &str) -> bool {
    let local = LocalName::from(name);
    with_state(|s| s.page.has_attribute(node, &local))
}

fn node_attr(node: NodeId, name: &str) -> Option<String> {
    let local = LocalName::from(name);
    with_state(|s| {
        s.page
            .get_attribute(node, &local)
            .map(|(_, v)| v.to_owned())
    })
}

fn input_type_of_node(node: NodeId) -> String {
    node_attr(node, "type")
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "text".to_owned())
}

fn is_checkable_node(node: NodeId) -> bool {
    node_tag_lower(node) == "input"
        && matches!(input_type_of_node(node).as_str(), "checkbox" | "radio")
}

fn node_has_activation_behavior(node: NodeId) -> bool {
    let tag = node_tag_lower(node);
    match tag.as_str() {
        "a" | "area" => node_has_attr(node, "href"),
        "button" | "label" | "summary" => true,
        "input" => matches!(
            input_type_of_node(node).as_str(),
            "checkbox" | "radio" | "submit" | "image" | "reset" | "button"
        ),
        _ => false,
    }
}

fn find_checked_radio_peer(node: NodeId, name: &str) -> Option<NodeId> {
    if name.is_empty() {
        return None;
    }
    let root = with_state(|s| s.page.get_root_node(node));
    let candidates = with_state(|s| s.page.get_elements_by_tag_name(root, "input"));
    for candidate in candidates {
        if candidate == node {
            continue;
        }
        if node_tag_lower(candidate) == "input"
            && input_type_of_node(candidate) == "radio"
            && node_attr(candidate, "name").as_deref() == Some(name)
            && with_state(|s| s.page.input_checked(candidate))
        {
            return Some(candidate);
        }
    }
    None
}

fn find_ancestor_form(node: NodeId) -> Option<NodeId> {
    let mut cur = with_state(|s| s.page.parent_node(node));
    while let Some(n) = cur {
        if node_tag_lower(n) == "form" {
            return Some(n);
        }
        cur = with_state(|s| s.page.parent_node(n));
    }
    None
}

fn find_labelable_descendant(node: NodeId) -> Option<NodeId> {
    let tag = node_tag_lower(node);
    if matches!(
        tag.as_str(),
        "input" | "button" | "select" | "textarea" | "meter" | "output" | "progress"
    ) {
        if tag == "input" && input_type_of_node(node) == "hidden" {
            return None;
        }
        return Some(node);
    }
    let children = with_state(|s| s.page.child_nodes(node));
    for child in children {
        if let Some(found) = find_labelable_descendant(child) {
            return Some(found);
        }
    }
    None
}

fn find_label_control(label: NodeId) -> Option<NodeId> {
    if let Some(for_id) = node_attr(label, "for") {
        let id = for_id.trim().to_owned();
        if !id.is_empty() {
            let root = with_state(|s| s.page.get_root_node(label));
            let all = with_state(|s| s.page.get_elements_by_tag_name(root, "*"));
            for candidate in all {
                if node_attr(candidate, "id").as_deref() == Some(id.as_str()) {
                    return Some(candidate);
                }
            }
        }
    }
    let children = with_state(|s| s.page.child_nodes(label));
    for child in children {
        if let Some(found) = find_labelable_descendant(child) {
            return Some(found);
        }
    }
    None
}

fn run_activation_behavior(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    target_node: Option<NodeId>,
) {
    let tag = node_tag_lower(node);
    match tag.as_str() {
        "a" | "area" => {
            if let Some(href) = node_attr(node, "href") {
                if let Some(code) = href.strip_prefix("javascript:") {
                    let code = code.to_owned();
                    let _ = vm.eval_source(&code, host);
                } else if let Some(resolved) = with_state(|s| s.resolve_url(&href)) {
                    let old_url = with_state(|s| s.url.clone());
                    let same_document =
                        resolved.as_str().split('#').next() == old_url.as_str().split('#').next();
                    if same_document && resolved != old_url {
                        with_state_mut(|s| s.url = resolved.clone());
                        let _ = dispatch_hashchange(vm, host, old_url.as_str(), resolved.as_str());
                    }
                }
            }
        }
        "button" | "input" => {
            let ty = if tag == "button" {
                node_attr(node, "type")
                    .map(|t| t.trim().to_ascii_lowercase())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "submit".to_owned())
            } else {
                input_type_of_node(node)
            };
            if matches!(ty.as_str(), "submit" | "image" | "reset")
                && !node_has_attr(node, "disabled")
                && let Some(form) = find_ancestor_form(node)
                && with_state(|s| s.page.is_connected(form))
            {
                let event_type = if ty == "reset" { "reset" } else { "submit" };
                let event = create_event_obj(vm, host, "Event", event_type, true, true);
                let form_val = wrap_node_value(vm, form);
                let _ = dispatch_event_core(vm, host, TargetKey::Node(form), form_val, event);
            }
        }
        "label" => {
            let target_is_interactive = target_node.is_some_and(|target| {
                target != node
                    && matches!(
                        node_tag_lower(target).as_str(),
                        "input"
                            | "button"
                            | "select"
                            | "textarea"
                            | "a"
                            | "area"
                            | "audio"
                            | "video"
                            | "details"
                            | "iframe"
                            | "label"
                            | "summary"
                    )
            });
            if !target_is_interactive
                && let Some(control) = find_label_control(node)
                && !node_has_attr(control, "disabled")
            {
                perform_click_on_node(vm, host, control);
            }
        }
        "summary" => {
            if let Some(details) = with_state(|s| s.page.parent_node(node))
                && node_tag_lower(details) == "details"
            {
                if node_has_attr(details, "open") {
                    let local = LocalName::from("open");
                    with_state_mut(|s| {
                        s.page.remove_attribute(details, &local);
                    });
                } else {
                    let local = LocalName::from("open");
                    with_state_mut(|s| {
                        s.page.set_attribute(details, local, "");
                    });
                }
                let event = create_event_obj(vm, host, "Event", "toggle", false, false);
                let details_val = wrap_node_value(vm, details);
                let _ = dispatch_event_core(vm, host, TargetKey::Node(details), details_val, event);
            }
        }
        _ => {}
    }
}

fn dispatch_event_core(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_key: TargetKey,
    target_val: Value,
    event_val: Value,
) -> Result<bool, JsError> {
    let event_obj = event_val
        .as_object()
        .ok_or_else(|| type_error("dispatchEvent requires an Event object"))?;
    if event_hidden_flag(vm, host, event_val, "__ks_dispatching") {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The event is already being dispatched.",
        ));
    }
    let type_value = get_prop_named(vm, host, event_val, "type")?;
    let event_type = value_to_string(vm, host, type_value)?;
    let bubbles = get_prop_bool(vm, host, event_val, "bubbles");
    let kind = event_kind_string(vm, host, event_val);
    let cat_bit = event_category_bit(&event_type);
    let path = with_state(|s| EventRegistry::build_path(&s.page.doc, target_key));

    set_hidden(vm, host, event_obj, "__ks_dispatching", Value::TRUE)?;
    let _ = set_prop_named(vm, host, event_val, "target", target_val);
    let _ = set_prop_named(vm, host, event_val, "srcElement", target_val);
    let mut path_values = Vec::with_capacity(path.len());
    for &key in &path {
        path_values.push(target_key_value(vm, key));
    }
    let path_array = make_js_array(vm, host, &path_values, None);
    let _ = set_hidden(vm, host, event_obj, "__ks_path", path_array);

    let is_click_mouse =
        event_type == "click" && matches!(kind.as_str(), "MouseEvent" | "PointerEvent");
    let activation_node: Option<NodeId> = if is_click_mouse {
        let mut found = None;
        for (index, &key) in path.iter().enumerate() {
            if index > 0 && !bubbles {
                break;
            }
            if let TargetKey::Node(node) = key
                && node_has_activation_behavior(node)
            {
                found = Some(node);
                break;
            }
        }
        found
    } else {
        None
    };

    let mut checkable_state: Option<(NodeId, bool, bool, Option<NodeId>)> = None;
    if let Some(node) = activation_node
        && is_checkable_node(node)
    {
        let was_checked = with_state(|s| s.page.input_checked(node));
        let is_radio = input_type_of_node(node) == "radio";
        let peer = if is_radio && !was_checked {
            find_checked_radio_peer(node, &node_attr(node, "name").unwrap_or_default())
        } else {
            None
        };
        with_state_mut(|s| {
            s.page
                .set_input_checked(node, if is_radio { true } else { !was_checked });
        });
        if let Some(peer_node) = peer {
            with_state_mut(|s| s.page.set_input_checked(peer_node, false));
        }
        checkable_state = Some((node, was_checked, is_radio, peer));
    }

    let previous_event = with_state_mut(|s| {
        let prev = s.events.current_event;
        s.events.current_event = event_val;
        prev
    });

    let mut stop_immediate = false;
    if path.len() > 1 {
        for &key in path.iter().skip(1).rev() {
            if event_stop_propagation_flag(vm, host, event_val) {
                break;
            }
            let current = target_key_value(vm, key);
            let _ = set_prop_named(vm, host, event_val, "currentTarget", current);
            let _ = set_prop_named(vm, host, event_val, "eventPhase", Value::from_i32(1));
            let (stop, _) = dispatch_invoke_pass(
                vm,
                host,
                key,
                &event_type,
                cat_bit,
                true,
                false,
                current,
                event_val,
            );
            if stop {
                stop_immediate = true;
                break;
            }
        }
    }

    if !stop_immediate && !event_stop_propagation_flag(vm, host, event_val) {
        let current = target_val;
        let _ = set_prop_named(vm, host, event_val, "currentTarget", current);
        let _ = set_prop_named(vm, host, event_val, "eventPhase", Value::from_i32(2));
        let (stop_capture, _) = dispatch_invoke_pass(
            vm,
            host,
            target_key,
            &event_type,
            cat_bit,
            true,
            false,
            current,
            event_val,
        );
        if stop_capture {
            stop_immediate = true;
        }
        if !stop_immediate && !event_stop_propagation_flag(vm, host, event_val) {
            ensure_inline_handler_from_attr(vm, host, target_key, &event_type);
            let (stop_bubble, listeners) = dispatch_invoke_pass(
                vm,
                host,
                target_key,
                &event_type,
                cat_bit,
                false,
                false,
                current,
                event_val,
            );
            if stop_bubble {
                stop_immediate = true;
            }
            if !stop_immediate {
                let on_name = format!("on{event_type}");
                let on_value = str_value(vm, &on_name);
                if let Ok(Some(desc)) = get_own_property_desc(vm, host, target_val, on_value)
                    && let Some(handler) = desc.value
                    && is_callable(vm, handler)
                    && !listeners.contains(&handler)
                {
                    if let Err(err) = invoke_listener(vm, host, handler, current, event_val) {
                        with_state_mut(|s| s.errors.push(format!("{err:?}")));
                    }
                }
            }
        }
    }

    if bubbles && !stop_immediate {
        for &key in path.iter().skip(1) {
            if event_stop_propagation_flag(vm, host, event_val) {
                break;
            }
            if matches!(event_type.as_str(), "submit" | "reset")
                && matches!(key, TargetKey::Node(node) if node_tag_lower(node) == "form")
            {
                break;
            }
            let current = target_key_value(vm, key);
            let _ = set_prop_named(vm, host, event_val, "currentTarget", current);
            let _ = set_prop_named(vm, host, event_val, "eventPhase", Value::from_i32(3));
            ensure_inline_handler_from_attr(vm, host, key, &event_type);
            let (stop, _) = dispatch_invoke_pass(
                vm,
                host,
                key,
                &event_type,
                cat_bit,
                false,
                false,
                current,
                event_val,
            );
            if stop {
                stop_immediate = true;
                break;
            }
        }
    }

    let _ = set_prop_named(vm, host, event_val, "currentTarget", Value::NULL);
    let _ = set_prop_named(vm, host, event_val, "eventPhase", Value::from_i32(0));
    let empty_path = make_js_array(vm, host, &[], None);
    let _ = set_hidden(vm, host, event_obj, "__ks_path", empty_path);
    let _ = set_hidden(vm, host, event_obj, "__ks_dispatching", Value::FALSE);
    let _ = set_hidden(vm, host, event_obj, "__ks_stopPropagation", Value::FALSE);
    let _ = set_hidden(
        vm,
        host,
        event_obj,
        "__ks_stopImmediatePropagation",
        Value::FALSE,
    );
    with_state_mut(|s| s.events.current_event = previous_event);

    let prevented = get_prop_named(vm, host, event_val, "defaultPrevented")
        .map(|v| to_bool(vm, v))
        .unwrap_or(false);

    if let Some(node) = activation_node {
        if let Some((node, was_checked, is_radio, peer)) = checkable_state {
            if prevented {
                with_state_mut(|s| s.page.set_input_checked(node, was_checked));
                if is_radio && let Some(peer_node) = peer {
                    with_state_mut(|s| s.page.set_input_checked(peer_node, true));
                }
            } else if with_state(|s| s.page.is_connected(node)) {
                let input_event = create_event_obj(vm, host, "InputEvent", "input", true, false);
                let input_target = wrap_node_value(vm, node);
                let _ =
                    dispatch_event_core(vm, host, TargetKey::Node(node), input_target, input_event);
                let change_event = create_event_obj(vm, host, "Event", "change", true, false);
                let change_target = wrap_node_value(vm, node);
                let _ = dispatch_event_core(
                    vm,
                    host,
                    TargetKey::Node(node),
                    change_target,
                    change_event,
                );
            }
        } else if !prevented {
            let target_node = match target_key {
                TargetKey::Node(node) => Some(node),
                _ => None,
            };
            run_activation_behavior(vm, host, node, target_node);
        }
    }

    Ok(!prevented)
}

fn dispatch_event_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event = arg(args, 0);
    let Some(event_obj) = event.as_object() else {
        return Err(type_error(
            "Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.",
        ));
    };
    let kind_value = get_hidden(vm, host, event_obj, "__ks_kind").unwrap_or(Value::UNDEFINED);
    if kind_value.is_undefined() {
        return Err(type_error(
            "Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.",
        ));
    }
    if event_hidden_flag(vm, host, event, "__ks_dispatching") {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The event is already being dispatched.",
        ));
    }
    let current = get_prop_named(vm, host, event, "currentTarget")?;
    if !current.is_nullish() && !current.is_undefined() {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The event is already being dispatched.",
        ));
    }
    let Some(key) = target_key_for_value(vm, this) else {
        return Ok(Value::TRUE);
    };
    let _ = set_prop_named(vm, host, event, "isTrusted", Value::FALSE);
    let ok = dispatch_event_core(vm, host, key, this, event)?;
    Ok(bool_val(ok))
}

fn dispatch_event_local(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    key: TargetKey,
    _target_obj: Option<ObjectId>,
    target_val: Value,
    event: Value,
) -> Result<bool, JsError> {
    dispatch_event_core(vm, host, key, target_val, event)
}

fn dispatch_window_event_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
) -> Result<bool, JsError> {
    let global = global_object_value(vm);
    dispatch_event_local(
        vm,
        host,
        TargetKey::Window,
        global.as_object(),
        global,
        event,
    )
}

fn dispatch_object_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    event: Value,
) -> Result<bool, JsError> {
    dispatch_event_local(
        vm,
        host,
        TargetKey::Object(obj),
        Some(obj),
        Value::from_object(obj),
        event,
    )
}

// ---------------------------------------------------------------------------
// Timers and task scheduling
// ---------------------------------------------------------------------------

fn timer_schedule(
    vm: &mut Vm,
    delay: f64,
    interval: Option<f64>,
    callback: Value,
    args: Vec<Value>,
    is_raf: bool,
) -> Value {
    let id = with_state_mut(|s| s.timers.schedule(delay, interval, callback, args, is_raf));
    Value::from_u32(id)
}

fn timer_delay(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> f64 {
    let value = arg(args, 1);
    if value.is_undefined() {
        return 0.0;
    }
    value_to_number(vm, host, value).unwrap_or(0.0).max(0.0)
}

fn timer_args(args: &[Value]) -> Vec<Value> {
    args.get(2..).unwrap_or(&[]).to_vec()
}

fn set_timeout(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    let delay = timer_delay(vm, host, args);
    Ok(timer_schedule(
        vm,
        delay,
        None,
        callback,
        timer_args(args),
        false,
    ))
}

fn set_interval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    let delay = timer_delay(vm, host, args).max(4.0);
    Ok(timer_schedule(
        vm,
        delay,
        Some(delay),
        callback,
        timer_args(args),
        false,
    ))
}

fn clear_timer(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(id) = arg(args, 0).as_i32() {
        if id > 0 {
            with_state_mut(|s| s.timers.cancel(id as u32));
        }
    } else if let Some(f) = arg(args, 0).as_f64() {
        if f > 0.0 && f.is_finite() {
            with_state_mut(|s| s.timers.cancel(f as u32));
        }
    }
    Ok(Value::UNDEFINED)
}

fn request_animation_frame(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    Ok(timer_schedule(vm, 16.0, None, callback, Vec::new(), true))
}

fn cancel_animation_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    clear_timer(vm, host, this, args)
}

fn idle_deadline_time_remaining(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(50.0))
}

fn request_idle_callback(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    Ok(timer_schedule(
        vm,
        1.0,
        Some(-1.0),
        callback,
        Vec::new(),
        false,
    ))
}

fn cancel_idle_callback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    clear_timer(vm, host, this, args)
}

fn set_immediate(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    Ok(timer_schedule(
        vm,
        0.0,
        None,
        callback,
        timer_args(args),
        false,
    ))
}

fn queue_microtask_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(type_error("queueMicrotask callback is not callable"));
    }
    let resolved = promise_resolve(vm, host, Value::UNDEFINED)?;
    let then = get_prop_named(vm, host, resolved, "then")?;
    vm.call_value(then, resolved, &[callback], host)?;
    Ok(Value::UNDEFINED)
}

/// Maximum virtual clock advance during one timer drain, so long timeouts (e.g. webpack's
/// 120 s chunk timeout) do not fire during page load.
pub const MAX_TIMER_ADVANCE_MS: f64 = 2000.0;

/// Drains microtasks, flushes mutation observers, runs due timers, and reschedules intervals.
pub fn drain_timers_and_microtasks(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    max_steps: usize,
    advance_clock: bool,
    max_advance_ms: f64,
) -> Result<usize, JsError> {
    let base_now = with_state(|s| s.timers.now_ms);
    let mut steps = 0usize;
    while steps < max_steps {
        match wind::builtins::promise::drain_microtasks(vm, host, max_steps - steps) {
            Ok(count) => steps += count,
            Err(err) => {
                with_state_mut(|s| s.errors.push(format!("{err:?}")));
                steps += 1;
            }
        }
        let _ = crate::observers::flush_mutation_observers(vm, host);
        if steps >= max_steps {
            break;
        }
        let next = with_state_mut(|s| {
            let remaining = if advance_clock {
                (base_now + max_advance_ms.max(0.0) - s.timers.now_ms).max(0.0)
            } else {
                0.0
            };
            s.timers.pop_next(advance_clock, remaining)
        });
        let Some(entry) = next else {
            break;
        };
        steps += 1;
        let is_idle = entry.interval_ms == Some(-1.0);
        if let Some(interval) = entry.interval_ms
            && interval > 0.0
        {
            let due = with_state(|s| s.timers.now_ms) + interval;
            with_state_mut(|s| {
                s.timers.entries.push(crate::state::TimerEntry {
                    id: entry.id,
                    due_ms: due,
                    interval_ms: Some(interval),
                    callback: entry.callback,
                    args: entry.args.clone(),
                    is_raf: false,
                    cancelled: false,
                });
            });
        }
        let mut call_args = entry.args.clone();
        if entry.is_raf && call_args.is_empty() {
            let now = with_state(|s| s.timers.now_ms);
            call_args.push(Value::from_number(now));
        } else if is_idle {
            let deadline = make_idle_deadline(vm, host);
            call_args = vec![deadline];
        }
        let result = if is_callable(vm, entry.callback) {
            let this_val = global_object_value(vm);
            vm.call_value(entry.callback, this_val, &call_args, host)
        } else if let Some(sid) = entry.callback.as_string() {
            let source = vm.heap.strings.to_rust_string_lossy(sid);
            vm.eval_source(&source, host)
        } else {
            Ok(Value::UNDEFINED)
        };
        if let Err(err) = result {
            with_state_mut(|s| s.errors.push(format!("{err:?}")));
        }
    }
    if advance_clock {
        crate::observers::flush_layout_observers(vm, host);
        let _ = wind::builtins::promise::drain_microtasks(vm, host, 64);
        crate::observers::flush_mutation_observers(vm, host);
    }
    Ok(steps)
}

fn make_idle_deadline(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    let proto = registry_get(vm, host, "deadlineProto")
        .ok()
        .and_then(|v| v.as_object());
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "didTimeout", Value::FALSE);
    Value::from_object(obj)
}

// ---------------------------------------------------------------------------
// URL and URLSearchParams
// ---------------------------------------------------------------------------

fn get_hidden_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    name: &str,
) -> Result<Option<String>, JsError> {
    let value = get_hidden(vm, host, obj, name)?;
    if let Some(sid) = value.as_string() {
        Ok(Some(vm.heap.strings.to_rust_string_lossy(sid)))
    } else {
        Ok(None)
    }
}

fn url_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Option<ObjectId>, JsError> {
    if let Some(proto) = with_state(|s| s.protos.url) {
        return Ok(Some(proto));
    }
    let proto = proto_of_global(vm, host, "URL")?;
    with_state_mut(|s| s.protos.url = proto);
    Ok(proto)
}

fn url_from_obj(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> Result<Url, JsError> {
    let text = get_hidden_string(vm, host, obj, "__ks_url")?
        .ok_or_else(|| type_error("Illegal invocation"))?;
    Url::parse(&text).map_err(|_| type_error("Invalid URL"))
}

fn url_parse_with_base(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Option<Url>, JsError> {
    let input = value_to_string(vm, host, arg(args, 0))?;
    let base_arg = arg(args, 1);
    if !base_arg.is_undefined() {
        let base_text = value_to_string(vm, host, base_arg)?;
        let Ok(base) = Url::parse(&base_text) else {
            return Ok(None);
        };
        return Ok(base.join(&input).ok());
    }
    Ok(Url::parse(&input).ok())
}

fn store_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    url: &Url,
) -> Result<(), JsError> {
    let text = str_value(vm, url.as_str());
    set_hidden(vm, host, obj, "__ks_url", text)?;
    let params_obj = get_hidden(vm, host, obj, "__ks_params_obj")?;
    if let Some(pid) = params_obj.as_object() {
        let query = url.query().unwrap_or("");
        let query_val = str_value(vm, query);
        set_hidden(vm, host, pid, "__ks_params", query_val)?;
    }
    Ok(())
}

fn url_params_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    owner: Option<ObjectId>,
    query: &str,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "URLSearchParams")?;
    let obj = new_object_with_proto(vm, proto);
    let encoded = str_value(vm, query);
    define_hidden(vm, host, obj, "__ks_params", encoded);
    if let Some(owner_id) = owner {
        define_hidden(vm, host, obj, "__ks_owner", Value::from_object(owner_id));
    } else {
        define_hidden(vm, host, obj, "__ks_owner", Value::NULL);
    }
    Ok(obj)
}

fn new_url_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    url: &Url,
) -> Result<ObjectId, JsError> {
    let proto = url_proto(vm, host)?;
    let obj = new_object_with_proto(vm, proto);
    let text = str_value(vm, url.as_str());
    define_hidden(vm, host, obj, "__ks_url", text);
    let query = url.query().unwrap_or("");
    let params = url_params_object(vm, host, Some(obj), query)?;
    define_hidden(vm, host, obj, "__ks_params_obj", Value::from_object(params));
    Ok(obj)
}

fn url_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("Invalid URL"));
    }
    let url = url_parse_with_base(vm, host, args)?.ok_or_else(|| type_error("Invalid URL"))?;
    Ok(Value::from_object(new_url_object(vm, host, &url)?))
}

fn url_can_parse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ok = url_parse_with_base(vm, host, args)?.is_some();
    Ok(bool_val(ok))
}

fn url_parse_static(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    match url_parse_with_base(vm, host, args)? {
        Some(url) => Ok(Value::from_object(new_url_object(vm, host, &url)?)),
        None => Ok(Value::NULL),
    }
}

fn url_create_object_url(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let r = with_state_mut(|s| s.next_random_u64());
    Ok(str_value(
        vm,
        &format!("blob:https://kitesurf.invalid/{r:016x}"),
    ))
}

fn url_revoke_object_url(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn url_href_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, url.as_str()))
}

fn url_href_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let _ = url_from_obj(vm, host, obj)?;
    let input = arg_string(vm, host, args, 0)?;
    let parsed = Url::parse(&input).map_err(|_| type_error("Invalid URL"))?;
    store_url(vm, host, obj, &parsed)?;
    Ok(Value::UNDEFINED)
}

fn url_mutate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    f: impl FnOnce(&mut Url, &str),
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let input = arg_string(vm, host, args, 0)?;
    let mut url = url_from_obj(vm, host, obj)?;
    f(&mut url, &input);
    store_url(vm, host, obj, &url)?;
    Ok(Value::UNDEFINED)
}

fn url_protocol_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, &format!("{}:", url.scheme())))
}

fn url_username_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, url.username()))
}

fn url_password_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, url.password().unwrap_or("")))
}

fn url_host_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    let text = match url.host_str() {
        Some(hostname) => match url.port() {
            Some(port) => format!("{hostname}:{port}"),
            None => hostname.to_owned(),
        },
        None => String::new(),
    };
    Ok(str_value(vm, &text))
}

fn url_hostname_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, url.host_str().unwrap_or("")))
}

fn url_port_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    let text = url.port().map(|p| p.to_string()).unwrap_or_default();
    Ok(str_value(vm, &text))
}

fn url_pathname_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, url.path()))
}

fn url_search_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    let text = url.query().map(|q| format!("?{q}")).unwrap_or_default();
    Ok(str_value(vm, &text))
}

fn url_hash_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    let text = url.fragment().map(|f| format!("#{f}")).unwrap_or_default();
    Ok(str_value(vm, &text))
}

fn url_origin_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, &url.origin().ascii_serialization()))
}

fn url_search_params_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let existing = get_hidden(vm, host, obj, "__ks_params_obj")?;
    if let Some(id) = existing.as_object() {
        return Ok(Value::from_object(id));
    }
    let url = url_from_obj(vm, host, obj)?;
    let query = url.query().unwrap_or("");
    let params = url_params_object(vm, host, Some(obj), query)?;
    define_hidden(vm, host, obj, "__ks_params_obj", Value::from_object(params));
    Ok(Value::from_object(params))
}

fn url_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    url_href_getter(vm, host, this, &[])
}

fn install_url(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.url = Some(proto));
    let ctor = install_ctor(vm, host, "URL", proto, url_ctor);
    install_accessor(
        vm,
        host,
        proto,
        "href",
        Some(url_href_getter),
        Some(url_href_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "protocol",
        Some(url_protocol_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let _ = u.set_scheme(s.trim_end_matches(':'));
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "username",
        Some(url_username_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let _ = u.set_username(s);
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "password",
        Some(url_password_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let _ = u.set_password(if s.is_empty() { None } else { Some(s) });
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "host",
        Some(url_host_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                if s.is_empty() {
                    let _ = u.set_host(None);
                } else {
                    let _ = u.set_host(Some(s));
                }
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "hostname",
        Some(url_hostname_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                if s.is_empty() {
                    let _ = u.set_host(None);
                } else {
                    let _ = u.set_host(Some(s));
                }
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "port",
        Some(url_port_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                if s.is_empty() {
                    let _ = u.set_port(None);
                } else if let Ok(p) = s.parse::<u16>() {
                    let _ = u.set_port(Some(p));
                }
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "pathname",
        Some(url_pathname_getter),
        Some(|vm, host, this, args| url_mutate(vm, host, this, args, |u, s| u.set_path(s))),
    );
    install_accessor(
        vm,
        host,
        proto,
        "search",
        Some(url_search_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let q = s.strip_prefix('?').unwrap_or(s);
                if q.is_empty() {
                    u.set_query(None);
                } else {
                    u.set_query(Some(q));
                }
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "hash",
        Some(url_hash_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let f = s.strip_prefix('#').unwrap_or(s);
                if f.is_empty() {
                    u.set_fragment(None);
                } else {
                    u.set_fragment(Some(f));
                }
            })
        }),
    );
    install_accessor(vm, host, proto, "origin", Some(url_origin_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "searchParams",
        Some(url_search_params_getter),
        None,
    );
    install_method(vm, host, proto, "toString", url_to_string);
    install_method(vm, host, proto, "toJSON", url_to_string);
    let url_tag = str_value(vm, "URL");
    install_symbol_data(vm, host, proto, "toStringTag", url_tag);
    install_method(vm, host, ctor, "canParse", url_can_parse);
    install_method(vm, host, ctor, "parse", url_parse_static);
    install_method(vm, host, ctor, "createObjectURL", url_create_object_url);
    install_method(vm, host, ctor, "revokeObjectURL", url_revoke_object_url);
}

// URLSearchParams

fn params_decode(text: &str) -> Vec<(String, String)> {
    let trimmed = text.strip_prefix('?').unwrap_or(text);
    url::form_urlencoded::parse(trimmed.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn params_encode(pairs: &[(String, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        serializer.append_pair(k, v);
    }
    serializer.finish()
}

fn params_from_obj(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<(String, String)>, JsError> {
    let text = get_hidden_string(vm, host, obj, "__ks_params")?
        .ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(params_decode(&text))
}

fn sync_owner_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    encoded: &str,
) -> Result<(), JsError> {
    let owner = get_hidden(vm, host, obj, "__ks_owner")?;
    let Some(owner_id) = owner.as_object() else {
        return Ok(());
    };
    let Ok(mut url) = url_from_obj(vm, host, owner_id) else {
        return Ok(());
    };
    if encoded.is_empty() {
        url.set_query(None);
    } else {
        url.set_query(Some(encoded));
    }
    let text = str_value(vm, url.as_str());
    set_hidden(vm, host, owner_id, "__ks_url", text)?;
    Ok(())
}

fn params_store(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    pairs: &[(String, String)],
) -> Result<(), JsError> {
    let encoded = params_encode(pairs);
    let value = str_value(vm, &encoded);
    set_hidden(vm, host, obj, "__ks_params", value)?;
    sync_owner_url(vm, host, obj, &encoded)
}

fn params_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "URLSearchParams")?;
    let obj = new_object_with_proto(vm, proto);
    let init = arg(args, 0);
    let mut pairs: Vec<(String, String)> = Vec::new();
    if init.is_object() {
        if let Some(init_id) = init.as_object()
            && let Some(text) = get_hidden_string(vm, host, init_id, "__ks_params")?
        {
            pairs = params_decode(&text);
        } else if is_array_value(vm, host, init) {
            let len = array_len(vm, host, init);
            for i in 0..len {
                let pair = get_element(vm, host, init, Value::from_i32(i as i32))?;
                let key_val = get_element(vm, host, pair, Value::from_i32(0))?;
                let value_val = get_element(vm, host, pair, Value::from_i32(1))?;
                let key = value_to_string(vm, host, key_val)?;
                let value = value_to_string(vm, host, value_val)?;
                pairs.push((key, value));
            }
        } else {
            let keys = own_property_keys(vm, host, init)?;
            for key in keys {
                let Some(sid) = key.as_string() else {
                    continue;
                };
                let key_text = vm.heap.strings.to_rust_string_lossy(sid);
                let atom = vm.intern(&key_text);
                let value = get_property(vm, host, init, atom)?;
                let value_text = value_to_string(vm, host, value)?;
                pairs.push((key_text, value_text));
            }
        }
    } else if !init.is_undefined() && !init.is_null() {
        let text = value_to_string(vm, host, init)?;
        pairs = params_decode(&text);
    }
    let encoded = params_encode(&pairs);
    let value = str_value(vm, &encoded);
    define_hidden(vm, host, obj, "__ks_params", value);
    define_hidden(vm, host, obj, "__ks_owner", Value::NULL);
    Ok(Value::from_object(obj))
}

fn params_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let pairs = params_from_obj(vm, host, obj)?;
    for (k, v) in pairs {
        if k == name {
            return Ok(str_value(vm, &v));
        }
    }
    Ok(Value::NULL)
}

fn params_get_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let pairs = params_from_obj(vm, host, obj)?;
    let items: Vec<Value> = pairs
        .into_iter()
        .filter(|(k, _)| *k == name)
        .map(|(_, v)| str_value(vm, &v))
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn params_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let value_filter = opt_string(vm, host, args, 1)?;
    let pairs = params_from_obj(vm, host, obj)?;
    let found = pairs
        .iter()
        .any(|(k, v)| *k == name && value_filter.as_ref().map_or(true, |want| v == want));
    Ok(bool_val(found))
}

fn params_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let value = arg_string(vm, host, args, 1)?;
    let mut pairs = params_from_obj(vm, host, obj)?;
    pairs.push((name, value));
    params_store(vm, host, obj, &pairs)?;
    Ok(Value::UNDEFINED)
}

fn params_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let value_filter = opt_string(vm, host, args, 1)?;
    let mut pairs = params_from_obj(vm, host, obj)?;
    pairs.retain(|(k, v)| !(*k == name && value_filter.as_ref().map_or(true, |want| v == want)));
    params_store(vm, host, obj, &pairs)?;
    Ok(Value::UNDEFINED)
}

fn params_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let value = arg_string(vm, host, args, 1)?;
    let mut pairs = params_from_obj(vm, host, obj)?;
    let mut replaced = false;
    let mut out = Vec::with_capacity(pairs.len() + 1);
    for (k, v) in pairs.drain(..) {
        if k == name {
            if !replaced {
                out.push((name.clone(), value.clone()));
                replaced = true;
            }
        } else {
            out.push((k, v));
        }
    }
    if !replaced {
        out.push((name, value));
    }
    params_store(vm, host, obj, &out)?;
    Ok(Value::UNDEFINED)
}

fn params_sort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let mut pairs = params_from_obj(vm, host, obj)?;
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    params_store(vm, host, obj, &pairs)?;
    Ok(Value::UNDEFINED)
}

fn params_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(type_error("callback is not a function"));
    }
    let this_arg = arg(args, 1);
    let mut encoded = get_hidden_string(vm, host, obj, "__ks_params")?
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let mut pairs = params_decode(&encoded);
    let mut index = 0usize;
    loop {
        let current = get_hidden_string(vm, host, obj, "__ks_params")?
            .ok_or_else(|| type_error("Illegal invocation"))?;
        if current != encoded {
            encoded = current;
            pairs = params_decode(&encoded);
        }
        if index >= pairs.len() {
            break;
        }
        let (k, v) = pairs[index].clone();
        let key_val = str_value(vm, &k);
        let value_val = str_value(vm, &v);
        vm.call_value(callback, this_arg, &[value_val, key_val, this], host)?;
        index += 1;
    }
    Ok(Value::UNDEFINED)
}

fn params_iter_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let target_val = get_hidden(vm, host, obj, "__ks_iter_params")?;
    let kind = get_hidden(vm, host, obj, "__ks_iter_kind")?
        .as_i32()
        .unwrap_or(2);
    let idx = get_hidden(vm, host, obj, "__ks_iter_index")?
        .as_i32()
        .unwrap_or(0);
    let result = {
        let __p = vm.intrinsics.object_proto;
        new_object_with_proto(vm, __p)
    };
    let Some(target) = target_val.as_object() else {
        define_prop(vm, host, result, "value", Value::UNDEFINED);
        define_prop(vm, host, result, "done", Value::TRUE);
        return Ok(Value::from_object(result));
    };
    let pairs = params_from_obj(vm, host, target)?;
    if idx < 0 || (idx as usize) >= pairs.len() {
        define_prop(vm, host, result, "value", Value::UNDEFINED);
        define_prop(vm, host, result, "done", Value::TRUE);
        return Ok(Value::from_object(result));
    }
    let (k, v) = &pairs[idx as usize];
    set_hidden(vm, host, obj, "__ks_iter_index", Value::from_i32(idx + 1))?;
    let value = match kind {
        0 => str_value(vm, k),
        1 => str_value(vm, v),
        _ => {
            let key_val = str_value(vm, k);
            let value_val = str_value(vm, v);
            make_js_array(vm, host, &[key_val, value_val], None)
        }
    };
    define_prop(vm, host, result, "value", value);
    define_prop(vm, host, result, "done", Value::FALSE);
    Ok(Value::from_object(result))
}

fn params_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    if get_hidden_string(vm, host, obj, "__ks_params")?.is_none() {
        return Err(type_error("Illegal invocation"));
    }
    let Some(iter_proto) = registry_get(vm, host, "paramsIterProto")?.as_object() else {
        return Err(type_error("URLSearchParams iterator prototype missing"));
    };
    let iter = new_object_with_proto(vm, Some(iter_proto));
    define_hidden(vm, host, iter, "__ks_iter_params", Value::from_object(obj));
    define_hidden(vm, host, iter, "__ks_iter_kind", Value::from_i32(kind));
    define_hidden(vm, host, iter, "__ks_iter_index", Value::from_i32(0));
    Ok(Value::from_object(iter))
}

fn params_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    params_iterator(vm, host, this, 0)
}

fn params_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    params_iterator(vm, host, this, 1)
}

fn params_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    params_iterator(vm, host, this, 2)
}

fn params_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let pairs = params_from_obj(vm, host, obj)?;
    let encoded = params_encode(&pairs);
    Ok(str_value(vm, &encoded))
}

fn params_size_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let pairs = params_from_obj(vm, host, obj)?;
    Ok(Value::from_u32(pairs.len() as u32))
}

fn install_url_search_params(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.url_search_params = Some(proto));
    install_ctor(vm, host, "URLSearchParams", proto, params_ctor);
    install_method(vm, host, proto, "get", params_get);
    install_method(vm, host, proto, "getAll", params_get_all);
    install_method(vm, host, proto, "has", params_has);
    install_method(vm, host, proto, "append", params_append);
    install_method(vm, host, proto, "delete", params_delete);
    install_method(vm, host, proto, "set", params_set);
    install_method(vm, host, proto, "sort", params_sort);
    install_method(vm, host, proto, "forEach", params_for_each);
    install_method(vm, host, proto, "keys", params_keys);
    install_method(vm, host, proto, "values", params_values);
    install_method(vm, host, proto, "entries", params_entries);
    install_method(vm, host, proto, "toString", params_to_string);
    // WebIDL iterable: [Symbol.iterator] is the same function object as entries().
    if let Ok(entries_fn) = get_prop_named(vm, host, Value::from_object(proto), "entries") {
        install_symbol_data(vm, host, proto, "iterator", entries_fn);
    }
    let params_tag = str_value(vm, "URLSearchParams");
    install_symbol_data(vm, host, proto, "toStringTag", params_tag);
    install_accessor(vm, host, proto, "size", Some(params_size_getter), None);

    let iter_proto = make_proto(vm, None);
    install_method(vm, host, iter_proto, "next", params_iter_next);
    install_symbol_method(vm, host, iter_proto, "iterator", iter_self);
    let iter_tag = str_value(vm, "URLSearchParams Iterator");
    install_symbol_data(vm, host, iter_proto, "toStringTag", iter_tag);
    let _ = registry_set(vm, host, "paramsIterProto", Value::from_object(iter_proto));
}

// ---------------------------------------------------------------------------
// location and history
// ---------------------------------------------------------------------------

fn dispatch_hashchange(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    old_url: &str,
    new_url: &str,
) -> Result<(), JsError> {
    let event = create_event_obj(vm, host, "HashChangeEvent", "hashchange", false, false);
    if event.is_object() {
        let old_val = str_value(vm, old_url);
        let new_val = str_value(vm, new_url);
        let _ = set_prop_named(vm, host, event, "oldURL", old_val);
        let _ = set_prop_named(vm, host, event, "newURL", new_val);
        let _ = dispatch_window_event_value(vm, host, event);
    }
    Ok(())
}

fn location_href_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let text = with_state(|s| s.url.to_string());
    Ok(str_value(vm, &text))
}

fn location_href_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string(vm, host, args, 0)?;
    let resolved = with_state(|s| s.resolve_url(&input));
    let Some(new_url) = resolved else {
        return Err(throw_dom_exception(vm, host, "SyntaxError", "Invalid URL"));
    };
    let old_url = with_state(|s| s.url.clone());
    let mut old_no_frag = old_url.clone();
    old_no_frag.set_fragment(None);
    let mut new_no_frag = new_url.clone();
    new_no_frag.set_fragment(None);
    with_state_mut(|s| s.url = new_url.clone());
    if old_no_frag == new_no_frag && old_url != new_url {
        dispatch_hashchange(vm, host, old_url.as_str(), new_url.as_str())?;
    }
    Ok(Value::UNDEFINED)
}

fn location_string_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
    f: fn(&Url) -> String,
) -> Result<Value, JsError> {
    let text = with_state(|s| f(&s.url));
    Ok(str_value(vm, &text))
}

fn location_protocol_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| format!("{}:", u.scheme()))
}

fn location_host_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| match u.host_str() {
        Some(h) => match u.port() {
            Some(p) => format!("{h}:{p}"),
            None => h.to_owned(),
        },
        None => String::new(),
    })
}

fn location_hostname_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| {
        u.host_str().unwrap_or("").to_owned()
    })
}

fn location_port_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| {
        u.port().map(|p| p.to_string()).unwrap_or_default()
    })
}

fn location_pathname_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| u.path().to_owned())
}

fn location_search_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| {
        u.query().map(|q| format!("?{q}")).unwrap_or_default()
    })
}

fn location_hash_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| {
        u.fragment().map(|f| format!("#{f}")).unwrap_or_default()
    })
}

fn location_origin_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| u.origin().ascii_serialization())
}

fn location_hash_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string(vm, host, args, 0)?;
    let old_url = with_state(|s| s.url.clone());
    let mut new_url = old_url.clone();
    let fragment = input.strip_prefix('#').unwrap_or(&input);
    if fragment.is_empty() {
        new_url.set_fragment(None);
    } else {
        new_url.set_fragment(Some(fragment));
    }
    with_state_mut(|s| s.url = new_url.clone());
    if old_url != new_url {
        dispatch_hashchange(vm, host, old_url.as_str(), new_url.as_str())?;
    }
    Ok(Value::UNDEFINED)
}

fn location_pathname_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string(vm, host, args, 0)?;
    with_state_mut(|s| s.url.set_path(&input));
    Ok(Value::UNDEFINED)
}

fn location_search_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string(vm, host, args, 0)?;
    let query = input.strip_prefix('?').unwrap_or(&input);
    with_state_mut(|s| {
        if query.is_empty() {
            s.url.set_query(None);
        } else {
            s.url.set_query(Some(query));
        }
    });
    Ok(Value::UNDEFINED)
}

fn location_assign(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_href_setter(vm, host, this, args)
}

fn location_reload(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn location_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_href_getter(vm, host, this, args)
}

fn location_ancestor_origins(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(make_js_array(vm, host, &[], None))
}

fn install_location(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "Location", proto, illegal_constructor);
    install_accessor(
        vm,
        host,
        proto,
        "href",
        Some(location_href_getter),
        Some(location_href_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "protocol",
        Some(location_protocol_getter),
        None,
    );
    install_accessor(vm, host, proto, "host", Some(location_host_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "hostname",
        Some(location_hostname_getter),
        None,
    );
    install_accessor(vm, host, proto, "port", Some(location_port_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "pathname",
        Some(location_pathname_getter),
        Some(location_pathname_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "search",
        Some(location_search_getter),
        Some(location_search_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "hash",
        Some(location_hash_getter),
        Some(location_hash_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "origin",
        Some(location_origin_getter),
        None,
    );
    install_method(vm, host, proto, "assign", location_assign);
    install_method(vm, host, proto, "replace", location_assign);
    install_method(vm, host, proto, "reload", location_reload);
    install_method(vm, host, proto, "toString", location_to_string);
    install_accessor(
        vm,
        host,
        proto,
        "ancestorOrigins",
        Some(location_ancestor_origins),
        None,
    );
    let obj = new_object_with_proto(vm, Some(proto));
    with_state_mut(|s| s.location_obj = Some(obj));
    let global = global_object_id(vm);
    let getter = {
        let __a = vm.intern("get location");
        vm.register_native(__a, location_global_getter)
    };
    let setter = {
        let __a = vm.intern("set location");
        vm.register_native(__a, location_global_setter)
    };
    let key = intern_js_str(vm, "location");
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(getter),
        set: Some(setter),
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = define_own_property(vm, host, Value::from_object(global), key, &desc);
}

fn location_global_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(with_state(|s| s.location_obj)
        .map(Value::from_object)
        .unwrap_or(Value::NULL))
}

fn location_global_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_href_setter(vm, host, Value::UNDEFINED, args)
}

// history

fn history_length_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_u32(with_state(|s| {
        s.history_stack.len() as u32
    })))
}

fn history_state_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = with_state(|s| {
        s.history_stack
            .get(s.history_index)
            .map(|entry| entry.1)
            .unwrap_or(Value::NULL)
    });
    let _ = host;
    let _ = vm;
    Ok(value)
}

fn history_scroll_restoration_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_scroll_restoration")?;
    if value.is_undefined() {
        Ok(str_value(vm, "auto"))
    } else {
        Ok(value)
    }
}

fn history_scroll_restoration_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let text = arg_string(vm, host, args, 0)?;
    let value = str_value(vm, &text);
    set_hidden(vm, host, obj, "__ks_scroll_restoration", value)?;
    Ok(Value::UNDEFINED)
}

fn history_target_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Option<(String, Url)>, JsError> {
    let value = arg(args, 2);
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    let raw = value_to_string(vm, host, value)?;
    let resolved = with_state(|s| s.resolve_url(&raw));
    match resolved {
        Some(url) => Ok(Some((url.to_string(), url))),
        None => Err(type_error("Invalid URL")),
    }
}

fn history_push_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let state_value = arg(args, 0);
    let target = history_target_url(vm, host, args)?;
    with_state_mut(|s| {
        s.history_stack.truncate(s.history_index + 1);
        let url_string = match &target {
            Some((text, _)) => text.clone(),
            None => s.url.to_string(),
        };
        s.history_stack.push((url_string, state_value));
        s.history_index = s.history_stack.len() - 1;
        if let Some((_, url)) = &target {
            s.url = url.clone();
        }
    });
    Ok(Value::UNDEFINED)
}

fn history_replace_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let state_value = arg(args, 0);
    let target = history_target_url(vm, host, args)?;
    with_state_mut(|s| {
        let url_string = match &target {
            Some((text, _)) => text.clone(),
            None => s.url.to_string(),
        };
        if let Some(entry) = s.history_stack.get_mut(s.history_index) {
            entry.0 = url_string;
            entry.1 = state_value;
        }
        if let Some((_, url)) = &target {
            s.url = url.clone();
        }
    });
    Ok(Value::UNDEFINED)
}

fn history_go_delta(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    delta: i64,
) -> Result<Value, JsError> {
    if delta == 0 {
        return Ok(Value::UNDEFINED);
    }
    let moved = with_state_mut(|s| {
        let len = s.history_stack.len() as i64;
        let target = s.history_index as i64 + delta;
        if target < 0 || target >= len {
            return None;
        }
        s.history_index = target as usize;
        let entry = s.history_stack.get(s.history_index).cloned();
        if let Some((ref url_text, _)) = entry
            && let Ok(url) = Url::parse(url_text)
        {
            s.url = url;
        }
        entry
    });
    if let Some((_, state_value)) = moved {
        let event = create_event_obj(vm, host, "PopStateEvent", "popstate", false, false);
        if event.is_object() {
            let _ = set_prop_named(vm, host, event, "state", state_value);
            let _ = dispatch_window_event_value(vm, host, event);
        }
    }
    Ok(Value::UNDEFINED)
}

fn history_go(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let delta = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    history_go_delta(vm, host, delta as i64)
}

fn history_back(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    history_go_delta(vm, host, -1)
}

fn history_forward(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    history_go_delta(vm, host, 1)
}

fn install_history(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "History", proto, illegal_constructor);
    install_accessor(vm, host, proto, "length", Some(history_length_getter), None);
    install_accessor(vm, host, proto, "state", Some(history_state_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "scrollRestoration",
        Some(history_scroll_restoration_getter),
        Some(history_scroll_restoration_setter),
    );
    install_method(vm, host, proto, "pushState", history_push_state);
    install_method(vm, host, proto, "replaceState", history_replace_state);
    install_method(vm, host, proto, "go", history_go);
    install_method(vm, host, proto, "back", history_back);
    install_method(vm, host, proto, "forward", history_forward);
    let obj = new_object_with_proto(vm, Some(proto));
    with_state_mut(|s| s.history_obj = Some(obj));
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "history",
        Value::from_object(obj),
        true,
        true,
        true,
    );
}

fn illegal_constructor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

fn storage_is_session(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<(ObjectId, bool), JsError> {
    let obj = this_obj(this)?;
    let session = with_state(|s| s.session_storage_obj == Some(obj));
    Ok((obj, session))
}

fn storage_get_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    let key = arg_string(vm, host, args, 0)?;
    let value = with_state(|s| {
        let map = if session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        map.get(&key).cloned()
    });
    Ok(match value {
        Some(v) => str_value(vm, &v),
        None => Value::NULL,
    })
}

fn storage_set_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    let key = arg_string(vm, host, args, 0)?;
    let value = arg_string(vm, host, args, 1)?;
    with_state_mut(|s| {
        let map = if session {
            &mut s.session_storage
        } else {
            &mut s.local_storage
        };
        map.insert(key, value);
    });
    Ok(Value::UNDEFINED)
}

fn storage_remove_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    let key = arg_string(vm, host, args, 0)?;
    with_state_mut(|s| {
        let map = if session {
            &mut s.session_storage
        } else {
            &mut s.local_storage
        };
        map.remove(&key);
    });
    Ok(Value::UNDEFINED)
}

fn storage_clear(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    with_state_mut(|s| {
        let map = if session {
            &mut s.session_storage
        } else {
            &mut s.local_storage
        };
        map.clear();
    });
    Ok(Value::UNDEFINED)
}

fn storage_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    let index = value_to_number(vm, host, arg(args, 0)).unwrap_or(-1.0);
    if index < 0.0 || !index.is_finite() {
        return Ok(Value::NULL);
    }
    let index = index as usize;
    let key = with_state(|s| {
        let map = if session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        let mut keys: Vec<String> = map.keys().cloned().collect();
        keys.sort();
        keys.get(index).cloned()
    });
    Ok(match key {
        Some(k) => str_value(vm, &k),
        None => Value::NULL,
    })
}

fn storage_length_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    let len = with_state(|s| {
        let map = if session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        map.len() as u32
    });
    Ok(Value::from_u32(len))
}

fn install_storage(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.storage = Some(proto));
    install_ctor(vm, host, "Storage", proto, illegal_constructor);
    install_method(vm, host, proto, "getItem", storage_get_item);
    install_method(vm, host, proto, "setItem", storage_set_item);
    install_method(vm, host, proto, "removeItem", storage_remove_item);
    install_method(vm, host, proto, "clear", storage_clear);
    install_method(vm, host, proto, "key", storage_key);
    install_accessor(vm, host, proto, "length", Some(storage_length_getter), None);

    let local_handle = with_state_mut(|s| {
        s.host_objs
            .alloc(HostObjData::Storage { is_session: false })
    });
    let local = alloc_host_with_proto(vm, local_handle, Some(proto));
    let session_handle =
        with_state_mut(|s| s.host_objs.alloc(HostObjData::Storage { is_session: true }));
    let session = alloc_host_with_proto(vm, session_handle, Some(proto));
    with_state_mut(|s| {
        s.local_storage_obj = Some(local);
        s.session_storage_obj = Some(session);
    });
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "localStorage",
        Value::from_object(local),
        true,
        true,
        true,
    );
    install_data(
        vm,
        host,
        global,
        "sessionStorage",
        Value::from_object(session),
        true,
        true,
        true,
    );
}

// ---------------------------------------------------------------------------
// matchMedia and MediaQueryList
// ---------------------------------------------------------------------------

fn parse_media_px(text: &str) -> Option<f32> {
    let t = text.trim();
    if let Some(v) = t.strip_suffix("px") {
        v.trim().parse::<f32>().ok()
    } else if let Some(v) = t.strip_suffix("rem") {
        v.trim().parse::<f32>().ok().map(|n| n * 16.0)
    } else if let Some(v) = t.strip_suffix("em") {
        v.trim().parse::<f32>().ok().map(|n| n * 16.0)
    } else if t == "0" {
        Some(0.0)
    } else {
        t.parse::<f32>().ok()
    }
}

fn parse_ratio(text: &str) -> Option<f32> {
    let mut parts = text.split('/');
    let a = parts.next()?.trim().parse::<f32>().ok()?;
    let b = match parts.next() {
        Some(v) => v.trim().parse::<f32>().ok()?,
        None => 1.0,
    };
    if b == 0.0 { None } else { Some(a / b) }
}

fn eval_media_feature(feature: &str, value: &str, width: f32, height: f32) -> bool {
    match feature {
        "min-width" => parse_media_px(value).is_some_and(|v| width >= v),
        "max-width" => parse_media_px(value).is_some_and(|v| width <= v),
        "width" => parse_media_px(value).is_some_and(|v| (width - v).abs() <= 0.5),
        "min-height" => parse_media_px(value).is_some_and(|v| height >= v),
        "max-height" => parse_media_px(value).is_some_and(|v| height <= v),
        "height" => parse_media_px(value).is_some_and(|v| (height - v).abs() <= 0.5),
        "orientation" => match value {
            "landscape" => width >= height,
            "portrait" => height > width,
            _ => false,
        },
        "prefers-color-scheme" => value == "light",
        "prefers-reduced-motion" => value == "no-preference",
        "prefers-contrast" => value == "no-preference",
        "hover" | "any-hover" => value == "hover",
        "pointer" | "any-pointer" => value == "fine",
        "color" | "min-color" => value
            .parse::<f32>()
            .map(|v| v > 0.0)
            .unwrap_or(value == "1"),
        "monochrome" => value.parse::<f32>().map(|v| v == 0.0).unwrap_or(true),
        "aspect-ratio" => {
            parse_ratio(value).is_some_and(|r| height > 0.0 && ((width / height) - r).abs() < 0.01)
        }
        "min-aspect-ratio" => {
            parse_ratio(value).is_some_and(|r| height > 0.0 && (width / height) >= r - 0.01)
        }
        "max-aspect-ratio" => {
            parse_ratio(value).is_some_and(|r| height > 0.0 && (width / height) <= r + 0.01)
        }
        "min-resolution" => value
            .trim_end_matches("dppx")
            .trim()
            .parse::<f32>()
            .map(|v| v <= 1.0)
            .unwrap_or(false),
        "max-resolution" => value
            .trim_end_matches("dppx")
            .trim()
            .parse::<f32>()
            .map(|v| v >= 1.0)
            .unwrap_or(false),
        "resolution" => value
            .trim_end_matches("dppx")
            .trim()
            .parse::<f32>()
            .map(|v| (v - 1.0).abs() < 0.01)
            .unwrap_or(false),
        _ => false,
    }
}

fn eval_media_token(token: &str, width: f32, height: f32) -> bool {
    let t = token.trim().to_ascii_lowercase();
    if t.is_empty() {
        return true;
    }
    if t == "all" || t == "screen" {
        return true;
    }
    if t == "print" {
        return false;
    }
    if let Some(inner) = t.strip_prefix('(').and_then(|x| x.strip_suffix(')')) {
        let inner = inner.trim();
        if let Some((feature, value)) = inner.split_once(':') {
            return eval_media_feature(feature.trim(), value.trim(), width, height);
        }
        return match inner {
            "color" | "hover" | "pointer" | "any-hover" | "any-pointer" => true,
            "monochrome" => true,
            "width" => width > 0.0,
            "height" => height > 0.0,
            _ => false,
        };
    }
    false
}

fn evaluate_media_query(query: &str, width: f32, height: f32) -> bool {
    for part in query.split(',') {
        let mut text = part.trim().to_ascii_lowercase();
        let mut negate = false;
        if text.starts_with("not ") {
            negate = true;
            text = text[4..].trim().to_owned();
        } else if text.starts_with("only ") {
            text = text[5..].trim().to_owned();
        }
        let mut result = true;
        for token in text.split(" and ") {
            if !eval_media_token(token, width, height) {
                result = false;
                break;
            }
        }
        if negate {
            result = !result;
        }
        if result {
            return true;
        }
    }
    false
}

fn mql_add_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let callback = arg(args, 0);
    if callback.is_object() || is_callable(vm, callback) {
        let atom = vm.intern("change");
        with_state_mut(|s| {
            s.events.add_listener(
                TargetKey::Object(obj),
                atom,
                "change",
                callback,
                false,
                false,
                false,
            );
        });
    }
    let _ = host;
    Ok(Value::UNDEFINED)
}

fn mql_remove_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let callback = arg(args, 0);
    let atom = vm.intern("change");
    with_state_mut(|s| {
        s.events
            .remove_listener(TargetKey::Object(obj), atom, callback, false);
    });
    let _ = host;
    Ok(Value::UNDEFINED)
}

fn match_media(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let query = arg_string(vm, host, args, 0)?;
    let (width, height) = with_state(|s| {
        let vp = s.page.doc.viewport();
        (vp.width, vp.height)
    });
    let matches = evaluate_media_query(&query, width, height);
    let proto = proto_of_global(vm, host, "MediaQueryList")?;
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "media", &query);
    define_prop(vm, host, obj, "matches", bool_val(matches));
    define_prop(vm, host, obj, "onchange", Value::NULL);
    Ok(Value::from_object(obj))
}

fn install_match_media(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    with_state_mut(|s| s.protos.media_query_list = Some(proto));
    install_ctor(vm, host, "MediaQueryList", proto, illegal_constructor);
    install_method(vm, host, proto, "addListener", mql_add_listener);
    install_method(vm, host, proto, "removeListener", mql_remove_listener);
    let global = global_object_id(vm);
    install_method(vm, host, global, "matchMedia", match_media);
}

// ---------------------------------------------------------------------------
// Range, Selection, TreeWalker, NodeFilter
// ---------------------------------------------------------------------------

fn wrap_node_value(vm: &mut Vm, node: NodeId) -> Value {
    with_state_mut(|s| s.wrap_node(vm, node))
}

fn unwrap_node_arg(vm: &Vm, value: Value) -> Result<NodeId, JsError> {
    WaveWindState::unwrap_node(vm, value).ok_or_else(|| type_error("Parameter is not of type Node"))
}

fn get_hidden_node(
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

fn set_hidden_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
    node: NodeId,
) -> Result<(), JsError> {
    set_hidden(vm, host, obj, key, Value::from_u32(node.raw()))
}

fn get_hidden_usize(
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

fn node_child_index(page: &crate::traits::WavePage, parent: NodeId, child: NodeId) -> usize {
    page.child_nodes(parent)
        .iter()
        .position(|&n| n == child)
        .unwrap_or(0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RangeNode {
    Node(NodeId),
    Attr(ObjectId),
}

fn range_node_value(vm: &mut Vm, node: RangeNode) -> Value {
    match node {
        RangeNode::Node(n) => wrap_node_value(vm, n),
        RangeNode::Attr(id) => Value::from_object(id),
    }
}

fn unwrap_range_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<RangeNode, JsError> {
    if let Some(node) = WaveWindState::unwrap_node(vm, value) {
        return Ok(RangeNode::Node(node));
    }
    if let Some(id) = value.as_object()
        && let Ok(nt) = get_prop_named(vm, host, value, "nodeType")
        && (nt.as_i32() == Some(2) || nt.as_f64() == Some(2.0))
    {
        return Ok(RangeNode::Attr(id));
    }
    Err(type_error("Parameter is not of type Node"))
}

fn get_hidden_range_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
) -> Result<RangeNode, JsError> {
    let value = get_hidden(vm, host, obj, key)?;
    if let Some(i) = value.as_i32() {
        return NodeId::from_raw(i as u32)
            .map(RangeNode::Node)
            .ok_or_else(|| type_error("Invalid node"));
    }
    if let Some(f) = value.as_f64() {
        return NodeId::from_raw(f as u32)
            .map(RangeNode::Node)
            .ok_or_else(|| type_error("Invalid node"));
    }
    if let Some(id) = value.as_object() {
        return Ok(RangeNode::Attr(id));
    }
    Err(type_error("Illegal invocation"))
}

fn set_hidden_range_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
    node: RangeNode,
) -> Result<(), JsError> {
    let value = match node {
        RangeNode::Node(n) => Value::from_u32(n.raw()),
        RangeNode::Attr(id) => Value::from_object(id),
    };
    set_hidden(vm, host, obj, key, value)
}

fn range_bounds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<(RangeNode, usize, RangeNode, usize), JsError> {
    let sc = get_hidden_range_node(vm, host, obj, "__ks_start_container")?;
    let so = get_hidden_usize(vm, host, obj, "__ks_start_offset")?;
    let ec = get_hidden_range_node(vm, host, obj, "__ks_end_container")?;
    let eo = get_hidden_usize(vm, host, obj, "__ks_end_offset")?;
    Ok((sc, so, ec, eo))
}

fn range_node_type(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: RangeNode) -> u16 {
    match node {
        RangeNode::Node(n) => with_state(|s| s.page.node_type(n)),
        RangeNode::Attr(id) => {
            if let Ok(nt) = get_prop_named(vm, host, Value::from_object(id), "nodeType")
                && let Some(i) = nt.as_i32()
            {
                i as u16
            } else {
                2
            }
        }
    }
}

fn is_char_data_type(ty: u16) -> bool {
    matches!(ty, 3 | 4 | 7 | 8)
}

fn is_shadow_root_node(page: &crate::traits::WavePage, node: NodeId) -> bool {
    matches!(
        page.doc.links(node).map(|l| l.kind),
        Some(NodeKind::ShadowRoot)
    )
}

/// Light-tree parent: a ShadowRoot is a tree root, never a child of its host.
fn light_parent_node(page: &crate::traits::WavePage, node: NodeId) -> Option<NodeId> {
    if is_shadow_root_node(page, node) {
        return None;
    }
    page.parent_node(node)
}

fn light_root_node(page: &crate::traits::WavePage, node: NodeId) -> NodeId {
    let mut cur = node;
    while let Some(parent) = light_parent_node(page, cur) {
        cur = parent;
    }
    cur
}

fn light_is_inclusive_ancestor(
    page: &crate::traits::WavePage,
    ancestor: NodeId,
    node: NodeId,
) -> bool {
    let mut cur = Some(node);
    while let Some(n) = cur {
        if n == ancestor {
            return true;
        }
        cur = light_parent_node(page, n);
    }
    false
}

fn light_child_under(
    page: &crate::traits::WavePage,
    ancestor: NodeId,
    descendant: NodeId,
) -> Option<NodeId> {
    let mut cur = descendant;
    while let Some(parent) = light_parent_node(page, cur) {
        if parent == ancestor {
            return Some(cur);
        }
        cur = parent;
    }
    None
}

fn light_node_index(page: &crate::traits::WavePage, node: NodeId) -> usize {
    light_parent_node(page, node)
        .map(|p| node_child_index(page, p, node))
        .unwrap_or(0)
}

fn compare_node_points(
    page: &crate::traits::WavePage,
    a_node: NodeId,
    a_off: usize,
    b_node: NodeId,
    b_off: usize,
) -> i32 {
    if a_node == b_node {
        return match a_off.cmp(&b_off) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        };
    }
    if light_is_inclusive_ancestor(page, a_node, b_node) {
        if let Some(child) = light_child_under(page, a_node, b_node) {
            let idx = node_child_index(page, a_node, child);
            if a_off <= idx { -1 } else { 1 }
        } else {
            -1
        }
    } else if light_is_inclusive_ancestor(page, b_node, a_node) {
        if let Some(child) = light_child_under(page, b_node, a_node) {
            let idx = node_child_index(page, b_node, child);
            if b_off <= idx { 1 } else { -1 }
        } else {
            1
        }
    } else {
        let mut ancestors = Vec::new();
        let mut cur = Some(a_node);
        while let Some(n) = cur {
            ancestors.push(n);
            cur = light_parent_node(page, n);
        }
        let mut common = None;
        let mut cur = Some(b_node);
        while let Some(n) = cur {
            if ancestors.contains(&n) {
                common = Some(n);
                break;
            }
            cur = light_parent_node(page, n);
        }
        if let Some(common) = common
            && let Some(ca) = light_child_under(page, common, a_node)
            && let Some(cb) = light_child_under(page, common, b_node)
        {
            let ia = node_child_index(page, common, ca);
            let ib = node_child_index(page, common, cb);
            return match ia.cmp(&ib) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            };
        }
        let ra = light_root_node(page, a_node);
        let rb = light_root_node(page, b_node);
        match ra.raw().cmp(&rb.raw()) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }
    }
}

fn range_node_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: RangeNode,
) -> Result<usize, JsError> {
    let _ = (vm, host);
    match node {
        RangeNode::Attr(_) => Ok(0),
        RangeNode::Node(n) => Ok(with_state(|s| range_node_length_light(&s.page, n))),
    }
}

fn range_node_length_light(page: &crate::traits::WavePage, node: NodeId) -> usize {
    if is_char_data_type(page.node_type(node)) {
        range_char_data_len(page, node)
    } else {
        page.child_nodes(node).len()
    }
}

fn range_node_text(page: &crate::traits::WavePage, node: NodeId) -> String {
    if page.node_type(node) == 7 {
        page.doc
            .pi_info(node)
            .map(|info| info.data.clone())
            .unwrap_or_default()
    } else {
        page.text_content(node)
    }
}

fn range_char_data_len(page: &crate::traits::WavePage, node: NodeId) -> usize {
    range_node_text(page, node).encode_utf16().count()
}

fn range_node_parent(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: RangeNode,
) -> Option<RangeNode> {
    let _ = host;
    match node {
        RangeNode::Attr(_) => None,
        RangeNode::Node(n) => with_state(|s| light_parent_node(&s.page, n)).map(RangeNode::Node),
    }
}

fn range_node_index(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: RangeNode) -> usize {
    let _ = host;
    match node {
        RangeNode::Attr(_) => 0,
        RangeNode::Node(n) => with_state(|s| light_node_index(&s.page, n)),
    }
}

fn range_nodes_same_root(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: RangeNode,
    b: RangeNode,
) -> bool {
    match (a, b) {
        (RangeNode::Attr(x), RangeNode::Attr(y)) => x == y,
        (RangeNode::Node(x), RangeNode::Node(y)) => {
            with_state(|s| light_root_node(&s.page, x) == light_root_node(&s.page, y))
        }
        _ => {
            let _ = (vm, host);
            false
        }
    }
}

fn range_common_ancestor_light(
    page: &crate::traits::WavePage,
    start: NodeId,
    end: NodeId,
) -> Option<NodeId> {
    let mut container = start;
    loop {
        if light_is_inclusive_ancestor(page, container, end) {
            return Some(container);
        }
        container = light_parent_node(page, container)?;
    }
}

fn range_compare_points(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: RangeNode,
    a_off: usize,
    b: RangeNode,
    b_off: usize,
) -> i32 {
    let _ = (vm, host);
    match (a, b) {
        (RangeNode::Attr(x), RangeNode::Attr(y)) => {
            if x == y {
                match a_off.cmp(&b_off) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                }
            } else if x.raw() < y.raw() {
                -1
            } else {
                1
            }
        }
        (RangeNode::Attr(_), _) => -1,
        (_, RangeNode::Attr(_)) => 1,
        (RangeNode::Node(an), RangeNode::Node(bn)) => {
            with_state(|s| compare_node_points(&s.page, an, a_off, bn, b_off))
        }
    }
}

fn webidl_unsigned_long(n: f64) -> u32 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return 0;
    }
    n.trunc().rem_euclid(4294967296.0) as u32
}

fn webidl_unsigned_short(n: f64) -> u16 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return 0;
    }
    n.trunc().rem_euclid(65536.0) as u16
}

fn range_arg_offset(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> usize {
    let n = value_to_number(vm, host, arg(args, index)).unwrap_or(0.0);
    webidl_unsigned_long(n) as usize
}

fn range_set_boundary(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    node: RangeNode,
    offset: usize,
    is_start: bool,
) -> Result<(), JsError> {
    if range_node_type(vm, host, node) == 10 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Range boundary point cannot be a doctype.",
        ));
    }
    let len = range_node_length(vm, host, node)?;
    if offset > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Range boundary offset exceeds node length.",
        ));
    }
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if is_start {
        if !range_nodes_same_root(vm, host, sc, node)
            || range_compare_points(vm, host, node, offset, ec, eo) > 0
        {
            set_hidden_range_node(vm, host, obj, "__ks_end_container", node)?;
            set_hidden(
                vm,
                host,
                obj,
                "__ks_end_offset",
                Value::from_u32(offset as u32),
            )?;
        }
        set_hidden_range_node(vm, host, obj, "__ks_start_container", node)?;
        set_hidden(
            vm,
            host,
            obj,
            "__ks_start_offset",
            Value::from_u32(offset as u32),
        )?;
    } else {
        if !range_nodes_same_root(vm, host, sc, node)
            || range_compare_points(vm, host, node, offset, sc, so) < 0
        {
            set_hidden_range_node(vm, host, obj, "__ks_start_container", node)?;
            set_hidden(
                vm,
                host,
                obj,
                "__ks_start_offset",
                Value::from_u32(offset as u32),
            )?;
        }
        set_hidden_range_node(vm, host, obj, "__ks_end_container", node)?;
        set_hidden(
            vm,
            host,
            obj,
            "__ks_end_offset",
            Value::from_u32(offset as u32),
        )?;
    }
    Ok(())
}

fn range_live_register(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, range: ObjectId) {
    if let Ok(existing) = registry_get(vm, host, "liveRanges") {
        if existing.is_object() {
            let len = array_len(vm, host, existing);
            let _ = set_element(
                vm,
                host,
                existing,
                Value::from_i32(len as i32),
                Value::from_object(range),
                false,
            );
            return;
        }
    }
    let value = Value::from_object(range);
    let array = make_js_array(vm, host, &[value], None);
    let _ = registry_set(vm, host, "liveRanges", array);
}

fn set_range_live_bounds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    range_obj: ObjectId,
    start: (RangeNode, usize),
    end: (RangeNode, usize),
) {
    let _ = set_hidden_range_node(vm, host, range_obj, "__ks_start_container", start.0);
    let _ = set_hidden(
        vm,
        host,
        range_obj,
        "__ks_start_offset",
        Value::from_u32(start.1 as u32),
    );
    let _ = set_hidden_range_node(vm, host, range_obj, "__ks_end_container", end.0);
    let _ = set_hidden(
        vm,
        host,
        range_obj,
        "__ks_end_offset",
        Value::from_u32(end.1 as u32),
    );
}

fn range_live_remove_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    removed: NodeId,
    parent: NodeId,
    index: usize,
) {
    let Ok(ranges_val) = registry_get(vm, host, "liveRanges") else {
        return;
    };
    if !ranges_val.is_object() {
        return;
    }
    let len = array_len(vm, host, ranges_val);
    for i in 0..len {
        let Ok(range_val) = get_element(vm, host, ranges_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(range_obj) = range_val.as_object() else {
            continue;
        };
        let Ok((sc, so, ec, eo)) = range_bounds(vm, host, range_obj) else {
            continue;
        };
        let mut start = (sc, so);
        let mut end = (ec, eo);
        let start_desc = matches!(sc, RangeNode::Node(n)
            if with_state(|s| light_is_inclusive_ancestor(&s.page, removed, n)));
        let end_desc = matches!(ec, RangeNode::Node(n)
            if with_state(|s| light_is_inclusive_ancestor(&s.page, removed, n)));
        if start_desc {
            start = (RangeNode::Node(parent), index);
        } else if matches!(sc, RangeNode::Node(n) if n == parent) && so > index {
            start.1 = so - 1;
        }
        if end_desc {
            end = (RangeNode::Node(parent), index);
        } else if matches!(ec, RangeNode::Node(n) if n == parent) && eo > index {
            end.1 = eo - 1;
        }
        if start != (sc, so) || end != (ec, eo) {
            set_range_live_bounds(vm, host, range_obj, start, end);
        }
    }
}

fn range_live_pre_remove(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, removed: NodeId) {
    let (parent, index) = with_state(|s| {
        let parent = light_parent_node(&s.page, removed);
        let index = parent
            .map(|p| node_child_index(&s.page, p, removed))
            .unwrap_or(0);
        (parent, index)
    });
    let Some(parent) = parent else {
        return;
    };
    range_live_remove_node(vm, host, removed, parent, index);
}

fn range_live_insert_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, parent: NodeId, index: usize) {
    let Ok(ranges_val) = registry_get(vm, host, "liveRanges") else {
        return;
    };
    if !ranges_val.is_object() {
        return;
    }
    let len = array_len(vm, host, ranges_val);
    for i in 0..len {
        let Ok(range_val) = get_element(vm, host, ranges_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(range_obj) = range_val.as_object() else {
            continue;
        };
        let Ok((sc, so, ec, eo)) = range_bounds(vm, host, range_obj) else {
            continue;
        };
        let mut start = (sc, so);
        let mut end = (ec, eo);
        if matches!(sc, RangeNode::Node(n) if n == parent) && so > index {
            start.1 = so + 1;
        }
        if matches!(ec, RangeNode::Node(n) if n == parent) && eo > index {
            end.1 = eo + 1;
        }
        if start != (sc, so) || end != (ec, eo) {
            set_range_live_bounds(vm, host, range_obj, start, end);
        }
    }
}

fn range_live_split_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    old_node: NodeId,
    old_len: usize,
    offset: usize,
    parent_info: Option<(NodeId, usize)>,
    new_node: NodeId,
) {
    let Ok(ranges_val) = registry_get(vm, host, "liveRanges") else {
        return;
    };
    if !ranges_val.is_object() {
        return;
    }
    let len = array_len(vm, host, ranges_val);
    for i in 0..len {
        let Ok(range_val) = get_element(vm, host, ranges_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(range_obj) = range_val.as_object() else {
            continue;
        };
        let Ok((sc, so, ec, eo)) = range_bounds(vm, host, range_obj) else {
            continue;
        };
        let mut start = (sc, so);
        let mut end = (ec, eo);
        if let Some((parent, old_index)) = parent_info {
            if matches!(sc, RangeNode::Node(n) if n == old_node) && so > offset {
                start = (RangeNode::Node(new_node), so - offset);
            } else if matches!(sc, RangeNode::Node(n) if n == parent) && so > old_index {
                start.1 = so + 1;
            }
            if matches!(ec, RangeNode::Node(n) if n == old_node) && eo > offset {
                end = (RangeNode::Node(new_node), eo - offset);
            } else if matches!(ec, RangeNode::Node(n) if n == parent) && eo > old_index {
                end.1 = eo + 1;
            }
        } else {
            if matches!(sc, RangeNode::Node(n) if n == old_node) && so > offset && so <= old_len {
                start.1 = offset;
            }
            if matches!(ec, RangeNode::Node(n) if n == old_node) && eo > offset && eo <= old_len {
                end.1 = offset;
            }
        }
        if start != (sc, so) || end != (ec, eo) {
            set_range_live_bounds(vm, host, range_obj, start, end);
        }
    }
}

fn create_range_impl(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<ObjectId, JsError> {
    let proto = match with_state(|s| s.protos.range) {
        Some(p) => Some(p),
        None => {
            let p = proto_of_global(vm, host, "Range")?;
            with_state_mut(|s| s.protos.range = p);
            p
        }
    };
    let root = with_state(|s| s.page.document_root());
    let obj = new_object_with_proto(vm, proto);
    define_hidden(
        vm,
        host,
        obj,
        "__ks_start_container",
        Value::from_u32(root.raw()),
    );
    define_hidden(vm, host, obj, "__ks_start_offset", Value::from_i32(0));
    define_hidden(
        vm,
        host,
        obj,
        "__ks_end_container",
        Value::from_u32(root.raw()),
    );
    define_hidden(vm, host, obj, "__ks_end_offset", Value::from_i32(0));
    range_live_register(vm, host, obj);
    Ok(obj)
}

pub fn create_range(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    match create_range_impl(vm, host) {
        Ok(id) => Value::from_object(id),
        Err(_) => Value::NULL,
    }
}

fn range_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_object(create_range_impl(vm, host)?))
}

fn range_start_container_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_range_node(vm, host, obj, "__ks_start_container")?;
    Ok(range_node_value(vm, node))
}

fn range_start_offset_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    Ok(Value::from_u32(
        get_hidden_usize(vm, host, obj, "__ks_start_offset")? as u32,
    ))
}

fn range_end_container_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_range_node(vm, host, obj, "__ks_end_container")?;
    Ok(range_node_value(vm, node))
}

fn range_end_offset_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    Ok(Value::from_u32(
        get_hidden_usize(vm, host, obj, "__ks_end_offset")? as u32,
    ))
}

fn range_start_container_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let (_, _, ec, eo) = range_bounds(vm, host, obj)?;
    let so = get_hidden_usize(vm, host, obj, "__ks_start_offset")?;
    if !range_nodes_same_root(vm, host, node, ec)
        || range_compare_points(vm, host, node, so, ec, eo) > 0
    {
        set_hidden_range_node(vm, host, obj, "__ks_end_container", node)?;
        set_hidden(vm, host, obj, "__ks_end_offset", Value::from_u32(so as u32))?;
    }
    set_hidden_range_node(vm, host, obj, "__ks_start_container", node)?;
    Ok(Value::UNDEFINED)
}

fn range_start_offset_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let offset = range_arg_offset(vm, host, args, 0);
    let (sc, _, ec, eo) = range_bounds(vm, host, obj)?;
    if !range_nodes_same_root(vm, host, sc, ec)
        || range_compare_points(vm, host, sc, offset, ec, eo) > 0
    {
        set_hidden(
            vm,
            host,
            obj,
            "__ks_end_offset",
            Value::from_u32(offset as u32),
        )?;
    }
    set_hidden(
        vm,
        host,
        obj,
        "__ks_start_offset",
        Value::from_u32(offset as u32),
    )?;
    Ok(Value::UNDEFINED)
}

fn range_end_container_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let (sc, so, _, _) = range_bounds(vm, host, obj)?;
    let eo = get_hidden_usize(vm, host, obj, "__ks_end_offset")?;
    if !range_nodes_same_root(vm, host, sc, node)
        || range_compare_points(vm, host, node, eo, sc, so) < 0
    {
        set_hidden_range_node(vm, host, obj, "__ks_start_container", node)?;
        set_hidden(
            vm,
            host,
            obj,
            "__ks_start_offset",
            Value::from_u32(eo as u32),
        )?;
    }
    set_hidden_range_node(vm, host, obj, "__ks_end_container", node)?;
    Ok(Value::UNDEFINED)
}

fn range_end_offset_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let offset = range_arg_offset(vm, host, args, 0);
    let (sc, so, ec, _) = range_bounds(vm, host, obj)?;
    if !range_nodes_same_root(vm, host, sc, ec)
        || range_compare_points(vm, host, ec, offset, sc, so) < 0
    {
        set_hidden(
            vm,
            host,
            obj,
            "__ks_start_offset",
            Value::from_u32(offset as u32),
        )?;
    }
    set_hidden(
        vm,
        host,
        obj,
        "__ks_end_offset",
        Value::from_u32(offset as u32),
    )?;
    Ok(Value::UNDEFINED)
}

fn range_collapsed_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    Ok(bool_val(sc == ec && so == eo))
}

fn common_ancestor_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<RangeNode, JsError> {
    let (sc, _, ec, _) = range_bounds(vm, host, obj)?;
    let result = match (sc, ec) {
        (RangeNode::Attr(a), RangeNode::Attr(b)) => {
            if a == b {
                RangeNode::Attr(a)
            } else {
                RangeNode::Attr(a)
            }
        }
        (RangeNode::Node(sn), RangeNode::Node(en)) => {
            with_state(|s| match range_common_ancestor_light(&s.page, sn, en) {
                Some(n) => RangeNode::Node(n),
                None => RangeNode::Node(light_root_node(&s.page, sn)),
            })
        }
        (node, _) => node,
    };
    Ok(result)
}

fn range_common_ancestor_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = common_ancestor_node(vm, host, obj)?;
    Ok(range_node_value(vm, node))
}

fn range_set_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let offset = range_arg_offset(vm, host, args, 1);
    range_set_boundary(vm, host, obj, node, offset, true)?;
    Ok(Value::UNDEFINED)
}

fn range_set_end(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let offset = range_arg_offset(vm, host, args, 1);
    range_set_boundary(vm, host, obj, node, offset, false)?;
    Ok(Value::UNDEFINED)
}

fn range_boundary_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    args: &[Value],
    is_start: bool,
    after: bool,
) -> Result<Value, JsError> {
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let RangeNode::Node(n) = node else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Node has no parent.",
        ));
    };
    let parent = with_state(|s| s.page.parent_node(n));
    let Some(parent) = parent else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Node has no parent.",
        ));
    };
    let index = with_state(|s| node_child_index(&s.page, parent, n));
    let offset = if after { index + 1 } else { index };
    range_set_boundary(vm, host, obj, RangeNode::Node(parent), offset, is_start)?;
    Ok(Value::UNDEFINED)
}

fn range_set_start_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    range_boundary_before(vm, host, obj, args, true, false)
}

fn range_set_start_after(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    range_boundary_before(vm, host, obj, args, true, true)
}

fn range_set_end_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    range_boundary_before(vm, host, obj, args, false, false)
}

fn range_set_end_after(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    range_boundary_before(vm, host, obj, args, false, true)
}

fn range_select_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let RangeNode::Node(n) = node else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Node has no parent.",
        ));
    };
    let parent = with_state(|s| s.page.parent_node(n));
    let Some(parent) = parent else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Node has no parent.",
        ));
    };
    let index = with_state(|s| node_child_index(&s.page, parent, n));
    let parent_node = RangeNode::Node(parent);
    set_hidden_range_node(vm, host, obj, "__ks_start_container", parent_node)?;
    set_hidden(
        vm,
        host,
        obj,
        "__ks_start_offset",
        Value::from_u32(index as u32),
    )?;
    set_hidden_range_node(vm, host, obj, "__ks_end_container", parent_node)?;
    set_hidden(
        vm,
        host,
        obj,
        "__ks_end_offset",
        Value::from_u32((index + 1) as u32),
    )?;
    Ok(Value::UNDEFINED)
}

fn range_select_node_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    if range_node_type(vm, host, node) == 10 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Cannot select the contents of a doctype.",
        ));
    }
    let end = range_node_length(vm, host, node)?;
    set_hidden_range_node(vm, host, obj, "__ks_start_container", node)?;
    set_hidden(vm, host, obj, "__ks_start_offset", Value::from_i32(0))?;
    set_hidden_range_node(vm, host, obj, "__ks_end_container", node)?;
    set_hidden(
        vm,
        host,
        obj,
        "__ks_end_offset",
        Value::from_u32(end as u32),
    )?;
    Ok(Value::UNDEFINED)
}

fn range_collapse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let to_start = if arg(args, 0).is_undefined() {
        false
    } else {
        to_bool(vm, arg(args, 0))
    };
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if to_start {
        set_hidden_range_node(vm, host, obj, "__ks_end_container", sc)?;
        set_hidden(vm, host, obj, "__ks_end_offset", Value::from_u32(so as u32))?;
    } else {
        set_hidden_range_node(vm, host, obj, "__ks_start_container", ec)?;
        set_hidden(
            vm,
            host,
            obj,
            "__ks_start_offset",
            Value::from_u32(eo as u32),
        )?;
    }
    Ok(Value::UNDEFINED)
}

fn range_clone_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let clone = create_range_impl(vm, host)?;
    set_hidden_range_node(vm, host, clone, "__ks_start_container", sc)?;
    set_hidden(
        vm,
        host,
        clone,
        "__ks_start_offset",
        Value::from_u32(so as u32),
    )?;
    set_hidden_range_node(vm, host, clone, "__ks_end_container", ec)?;
    set_hidden(
        vm,
        host,
        clone,
        "__ks_end_offset",
        Value::from_u32(eo as u32),
    )?;
    Ok(Value::from_object(clone))
}

fn slice_units(text: &str, start: usize, end: Option<usize>) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let end = end.unwrap_or(units.len()).min(units.len());
    if start >= end {
        return String::new();
    }
    String::from_utf16_lossy(&units[start..end])
}

fn collect_contained_text(
    page: &crate::traits::WavePage,
    node: NodeId,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
    out: &mut String,
) {
    if page.node_type(node) == 3 {
        let data = range_node_text(page, node);
        let len = data.encode_utf16().count();
        if compare_node_points(page, node, 0, sc, so) > 0
            && compare_node_points(page, node, len, ec, eo) < 0
        {
            out.push_str(&data);
        }
        return;
    }
    for k in page.child_nodes(node) {
        collect_contained_text(page, k, sc, so, ec, eo, out);
    }
}

fn range_text_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<String, JsError> {
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let text = match (sc, ec) {
        (RangeNode::Node(sn), RangeNode::Node(en)) => with_state(|s| {
            let page = &s.page;
            if sn == en && page.node_type(sn) == 3 {
                let data = range_node_text(page, sn);
                return slice_units(&data, so, Some(eo));
            }
            let mut out = String::new();
            if page.node_type(sn) == 3 {
                let data = range_node_text(page, sn);
                out.push_str(&slice_units(&data, so, None));
            }
            let root = light_root_node(page, sn);
            collect_contained_text(page, root, sn, so, en, eo, &mut out);
            if page.node_type(en) == 3 {
                let data = range_node_text(page, en);
                out.push_str(&slice_units(&data, 0, Some(eo)));
            }
            out
        }),
        _ => String::new(),
    };
    Ok(text)
}

fn range_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let text = range_text_value(vm, host, obj)?;
    Ok(str_value(vm, &text))
}

fn range_clone_part(
    page: &mut crate::traits::WavePage,
    node: NodeId,
    offset: usize,
    count: usize,
) -> NodeId {
    let data = range_node_text(page, node);
    let sub = slice_units(&data, offset, Some(offset.saturating_add(count)));
    match page.node_type(node) {
        8 => page.create_comment(&sub),
        _ => page.create_text_node(&sub),
    }
}

fn range_node_contained(
    page: &crate::traits::WavePage,
    node: NodeId,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
) -> bool {
    if light_root_node(page, node) != light_root_node(page, sc) {
        return false;
    }
    let len = range_node_length_light(page, node);
    compare_node_points(page, node, 0, sc, so) > 0
        && compare_node_points(page, node, len, ec, eo) < 0
}

fn range_host_clonable(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> bool {
    let value = with_state_mut(|s| s.wrap_node(vm, node));
    if let Some(obj) = value.as_object() {
        get_hidden(vm, host, obj, "__ks_clonableShadow")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false)
    } else {
        false
    }
}

fn mark_range_host_clonable(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let value = with_state_mut(|s| s.wrap_node(vm, node));
    if let Some(obj) = value.as_object() {
        let _ = set_hidden(vm, host, obj, "__ks_clonableShadow", Value::TRUE);
    }
}

fn range_clone_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId, deep: bool) -> NodeId {
    let clone = with_state_mut(|s| s.page.clone_node(node, false));
    if deep {
        let kids = with_state(|s| s.page.child_nodes(node));
        for k in kids {
            let cloned = range_clone_node(vm, host, k, true);
            with_state_mut(|s| {
                s.page.append_child(clone, cloned);
            });
        }
    }
    copy_range_clonable_shadow(vm, host, node, clone);
    clone
}

fn copy_range_clonable_shadow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: NodeId,
    dest: NodeId,
) {
    let source_shadow = with_state(|s| {
        let shadow = s.page.doc.element(source).and_then(|el| el.shadow_root())?;
        let mode = s.page.doc.shadow_root_data(shadow).map(|d| d.mode)?;
        Some((shadow, mode))
    });
    let Some((source_shadow, mode)) = source_shadow else {
        return;
    };
    if !range_host_clonable(vm, host, source) {
        return;
    }
    if with_state(|s| {
        s.page
            .doc
            .element(dest)
            .and_then(|el| el.shadow_root())
            .is_some()
    }) {
        return;
    }
    let Some(new_shadow) = with_state_mut(|s| s.page.doc.attach_shadow(dest, mode)) else {
        return;
    };
    mark_range_host_clonable(vm, host, dest);
    let kids = with_state(|s| s.page.child_nodes(source_shadow));
    for k in kids {
        let cloned = range_clone_node(vm, host, k, true);
        with_state_mut(|s| {
            s.page.append_child(new_shadow, cloned);
        });
    }
}

fn range_append_fragment_child(frag: NodeId, child: NodeId) {
    with_state_mut(|s| {
        s.page.append_child(frag, child);
    });
}

fn range_clone_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frag: NodeId,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
) -> Result<(), JsError> {
    if sc == ec && so == eo {
        return Ok(());
    }
    let (sc_ty, ec_ty) = with_state(|s| (s.page.node_type(sc), s.page.node_type(ec)));
    if sc == ec && is_char_data_type(sc_ty) {
        let clone =
            with_state_mut(|s| range_clone_part(&mut s.page, sc, so, eo.saturating_sub(so)));
        range_append_fragment_child(frag, clone);
        return Ok(());
    }
    let _ = ec_ty;
    let Some(common) = with_state(|s| range_common_ancestor_light(&s.page, sc, ec)) else {
        return Ok(());
    };
    let (first_partial, last_partial, contained) = with_state(|s| {
        let page = &s.page;
        let first = if !light_is_inclusive_ancestor(page, sc, ec) {
            light_child_under(page, common, sc)
        } else {
            None
        };
        let last = if !light_is_inclusive_ancestor(page, ec, sc) {
            light_child_under(page, common, ec)
        } else {
            None
        };
        let mut contained = Vec::new();
        for child in page.child_nodes(common) {
            if range_node_contained(page, child, sc, so, ec, eo) {
                contained.push(child);
            }
        }
        (first, last, contained)
    });
    for &c in &contained {
        if with_state(|s| s.page.node_type(c)) == 10 {
            return Err(throw_dom_exception(
                vm,
                host,
                "HierarchyRequestError",
                "A doctype cannot be cloned.",
            ));
        }
    }
    if let Some(fp) = first_partial {
        let fp_ty = with_state(|s| s.page.node_type(fp));
        if is_char_data_type(fp_ty) {
            let len = with_state(|s| range_char_data_len(&s.page, sc));
            let clone =
                with_state_mut(|s| range_clone_part(&mut s.page, sc, so, len.saturating_sub(so)));
            range_append_fragment_child(frag, clone);
        } else {
            let clone = range_clone_node(vm, host, fp, false);
            range_append_fragment_child(frag, clone);
            let fp_len = with_state(|s| range_node_length_light(&s.page, fp));
            range_clone_into(vm, host, clone, sc, so, fp, fp_len)?;
        }
    }
    for c in contained {
        let clone = range_clone_node(vm, host, c, true);
        range_append_fragment_child(frag, clone);
    }
    if let Some(lp) = last_partial {
        let lp_ty = with_state(|s| s.page.node_type(lp));
        if is_char_data_type(lp_ty) {
            let clone = with_state_mut(|s| range_clone_part(&mut s.page, ec, 0, eo));
            range_append_fragment_child(frag, clone);
        } else {
            let clone = range_clone_node(vm, host, lp, false);
            range_append_fragment_child(frag, clone);
            range_clone_into(vm, host, clone, lp, 0, ec, eo)?;
        }
    }
    Ok(())
}

fn range_clone_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let frag = with_state_mut(|s| s.page.create_document_fragment());
    if let (RangeNode::Node(sn), RangeNode::Node(en)) = (sc, ec) {
        range_clone_into(vm, host, frag, sn, so, en, eo)?;
    }
    Ok(wrap_node_value(vm, frag))
}

fn range_extract_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frag: NodeId,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
    range_obj: Option<ObjectId>,
) -> Result<(), JsError> {
    if sc == ec && so == eo {
        return Ok(());
    }
    let (sc_ty, ec_ty) = with_state(|s| (s.page.node_type(sc), s.page.node_type(ec)));
    if sc == ec && is_char_data_type(sc_ty) {
        let clone =
            with_state_mut(|s| range_clone_part(&mut s.page, sc, so, eo.saturating_sub(so)));
        range_append_fragment_child(frag, clone);
        range_replace_data(vm, host, sc, so, eo.saturating_sub(so), "")?;
        return Ok(());
    }
    let _ = ec_ty;
    let Some(common) = with_state(|s| range_common_ancestor_light(&s.page, sc, ec)) else {
        return Ok(());
    };
    let (first_partial, last_partial, contained) = with_state(|s| {
        let page = &s.page;
        let first = if !light_is_inclusive_ancestor(page, sc, ec) {
            light_child_under(page, common, sc)
        } else {
            None
        };
        let last = if !light_is_inclusive_ancestor(page, ec, sc) {
            light_child_under(page, common, ec)
        } else {
            None
        };
        let mut contained = Vec::new();
        for child in page.child_nodes(common) {
            if range_node_contained(page, child, sc, so, ec, eo) {
                contained.push(child);
            }
        }
        (first, last, contained)
    });
    for &c in &contained {
        if with_state(|s| s.page.node_type(c)) == 10 {
            return Err(throw_dom_exception(
                vm,
                host,
                "HierarchyRequestError",
                "A doctype cannot be extracted.",
            ));
        }
    }
    let (new_node, new_offset) = with_state(|s| {
        let page = &s.page;
        if light_is_inclusive_ancestor(page, sc, ec) {
            (sc, so)
        } else {
            let mut reference = sc;
            loop {
                match light_parent_node(page, reference) {
                    Some(p) if !light_is_inclusive_ancestor(page, p, ec) => reference = p,
                    Some(p) => {
                        let index = node_child_index(page, p, reference);
                        break (p, index + 1);
                    }
                    None => break (sc, so),
                }
            }
        }
    });
    if let Some(range_obj) = range_obj {
        set_hidden_range_node(
            vm,
            host,
            range_obj,
            "__ks_start_container",
            RangeNode::Node(new_node),
        )?;
        set_hidden(
            vm,
            host,
            range_obj,
            "__ks_start_offset",
            Value::from_u32(new_offset as u32),
        )?;
        set_hidden_range_node(
            vm,
            host,
            range_obj,
            "__ks_end_container",
            RangeNode::Node(new_node),
        )?;
        set_hidden(
            vm,
            host,
            range_obj,
            "__ks_end_offset",
            Value::from_u32(new_offset as u32),
        )?;
    }
    if let Some(fp) = first_partial {
        let fp_ty = with_state(|s| s.page.node_type(fp));
        if is_char_data_type(fp_ty) {
            let len = with_state(|s| range_char_data_len(&s.page, sc));
            let clone =
                with_state_mut(|s| range_clone_part(&mut s.page, sc, so, len.saturating_sub(so)));
            range_append_fragment_child(frag, clone);
            range_replace_data(vm, host, sc, so, len.saturating_sub(so), "")?;
        } else {
            let clone = range_clone_node(vm, host, fp, false);
            range_append_fragment_child(frag, clone);
            let fp_len = with_state(|s| range_node_length_light(&s.page, fp));
            range_extract_into(vm, host, clone, sc, so, fp, fp_len, None)?;
        }
    }
    for c in contained {
        run_node_pre_remove(vm, host, c);
        with_state_mut(|s| {
            s.page.append_child(frag, c);
        });
    }
    if let Some(lp) = last_partial {
        let lp_ty = with_state(|s| s.page.node_type(lp));
        if is_char_data_type(lp_ty) {
            let clone = with_state_mut(|s| range_clone_part(&mut s.page, ec, 0, eo));
            range_append_fragment_child(frag, clone);
            range_replace_data(vm, host, ec, 0, eo, "")?;
        } else {
            let clone = range_clone_node(vm, host, lp, false);
            range_append_fragment_child(frag, clone);
            range_extract_into(vm, host, clone, lp, 0, ec, eo, None)?;
        }
    }
    Ok(())
}

fn range_extract_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let frag = with_state_mut(|s| s.page.create_document_fragment());
    if let (RangeNode::Node(sn), RangeNode::Node(en)) = (sc, ec) {
        range_extract_into(vm, host, frag, sn, so, en, eo, Some(obj))?;
    }
    Ok(wrap_node_value(vm, frag))
}

fn collect_nodes_to_remove(
    page: &crate::traits::WavePage,
    node: NodeId,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
    out: &mut Vec<NodeId>,
) {
    for child in page.child_nodes(node) {
        if range_node_contained(page, child, sc, so, ec, eo) {
            out.push(child);
        } else {
            collect_nodes_to_remove(page, child, sc, so, ec, eo, out);
        }
    }
}

fn range_delete_bounds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
    range_obj: Option<ObjectId>,
) -> Result<(), JsError> {
    if sc == ec && so == eo {
        return Ok(());
    }
    let (sc_ty, ec_ty) = with_state(|s| (s.page.node_type(sc), s.page.node_type(ec)));
    if sc == ec && is_char_data_type(sc_ty) {
        range_replace_data(vm, host, sc, so, eo.saturating_sub(so), "")?;
        return Ok(());
    }
    let Some(common) = with_state(|s| range_common_ancestor_light(&s.page, sc, ec)) else {
        return Ok(());
    };
    let mut nodes_to_remove = Vec::new();
    with_state(|s| {
        collect_nodes_to_remove(&s.page, common, sc, so, ec, eo, &mut nodes_to_remove);
    });
    let (new_node, new_offset) = with_state(|s| {
        let page = &s.page;
        if light_is_inclusive_ancestor(page, sc, ec) {
            (sc, so)
        } else {
            let mut reference = sc;
            loop {
                match light_parent_node(page, reference) {
                    Some(p) if !light_is_inclusive_ancestor(page, p, ec) => reference = p,
                    Some(p) => {
                        let index = node_child_index(page, p, reference);
                        break (p, index + 1);
                    }
                    None => break (sc, so),
                }
            }
        }
    });
    if let Some(range_obj) = range_obj {
        set_hidden_range_node(
            vm,
            host,
            range_obj,
            "__ks_start_container",
            RangeNode::Node(new_node),
        )?;
        set_hidden(
            vm,
            host,
            range_obj,
            "__ks_start_offset",
            Value::from_u32(new_offset as u32),
        )?;
        set_hidden_range_node(
            vm,
            host,
            range_obj,
            "__ks_end_container",
            RangeNode::Node(new_node),
        )?;
        set_hidden(
            vm,
            host,
            range_obj,
            "__ks_end_offset",
            Value::from_u32(new_offset as u32),
        )?;
    }
    if is_char_data_type(sc_ty) {
        let len = with_state(|s| range_char_data_len(&s.page, sc));
        range_replace_data(vm, host, sc, so, len.saturating_sub(so), "")?;
    }
    for node in nodes_to_remove {
        run_node_pre_remove(vm, host, node);
        let parent = with_state(|s| light_parent_node(&s.page, node));
        if let Some(parent) = parent {
            with_state_mut(|s| {
                s.page.remove_child(parent, node);
            });
        }
    }
    if is_char_data_type(ec_ty) {
        range_replace_data(vm, host, ec, 0, eo, "")?;
    }
    Ok(())
}

fn range_delete_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if let (RangeNode::Node(sn), RangeNode::Node(en)) = (sc, ec) {
        range_delete_bounds(vm, host, sn, so, en, eo, Some(obj))?;
    }
    Ok(Value::UNDEFINED)
}

fn adjust_data_offset(offset: usize, replace_at: usize, count: usize, new_len: usize) -> usize {
    if offset > replace_at && offset <= replace_at.saturating_add(count) {
        replace_at
    } else if offset > replace_at.saturating_add(count) {
        offset + new_len - count
    } else {
        offset
    }
}

fn range_live_replace_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    replace_at: usize,
    count: usize,
    new_len: usize,
) {
    let Ok(ranges_val) = registry_get(vm, host, "liveRanges") else {
        return;
    };
    if !ranges_val.is_object() {
        return;
    }
    let len = array_len(vm, host, ranges_val);
    for i in 0..len {
        let Ok(range_val) = get_element(vm, host, ranges_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(range_obj) = range_val.as_object() else {
            continue;
        };
        let Ok((sc, so, ec, eo)) = range_bounds(vm, host, range_obj) else {
            continue;
        };
        let mut start = (sc, so);
        let mut end = (ec, eo);
        let mut changed = false;
        if matches!(sc, RangeNode::Node(n) if n == node) {
            let adjusted = adjust_data_offset(so, replace_at, count, new_len);
            if adjusted != so {
                start.1 = adjusted;
                changed = true;
            }
        }
        if matches!(ec, RangeNode::Node(n) if n == node) {
            let adjusted = adjust_data_offset(eo, replace_at, count, new_len);
            if adjusted != eo {
                end.1 = adjusted;
                changed = true;
            }
        }
        if changed {
            let _ = set_hidden_range_node(vm, host, range_obj, "__ks_start_container", start.0);
            let _ = set_hidden(
                vm,
                host,
                range_obj,
                "__ks_start_offset",
                Value::from_u32(start.1 as u32),
            );
            let _ = set_hidden_range_node(vm, host, range_obj, "__ks_end_container", end.0);
            let _ = set_hidden(
                vm,
                host,
                range_obj,
                "__ks_end_offset",
                Value::from_u32(end.1 as u32),
            );
        }
    }
}

fn range_replace_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    replace_at: usize,
    count: usize,
    replacement: &str,
) -> Result<(), JsError> {
    let new_len = replacement.encode_utf16().count();
    range_live_replace_data(vm, host, node, replace_at, count, new_len);
    let new_data = with_state(|s| {
        let data = range_node_text(&s.page, node);
        let mut out = String::new();
        out.push_str(&slice_units(&data, 0, Some(replace_at)));
        out.push_str(replacement);
        out.push_str(&slice_units(&data, replace_at.saturating_add(count), None));
        out
    });
    with_state_mut(|s| {
        s.page.set_data(node, &new_data);
    });
    Ok(())
}

fn range_insert_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let new_node = unwrap_range_node(vm, host, arg(args, 0))?;
    let (sc, so, _, _) = range_bounds(vm, host, obj)?;
    let RangeNode::Node(sc_node) = sc else {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Cannot insert into an Attr node.",
        ));
    };
    let new_id = match new_node {
        RangeNode::Node(n) => {
            let ty = with_state(|s| s.page.node_type(n));
            if matches!(ty, 9 | 10) {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "HierarchyRequestError",
                    "Cannot insert this node.",
                ));
            }
            n
        }
        RangeNode::Attr(_) => {
            return Err(throw_dom_exception(
                vm,
                host,
                "HierarchyRequestError",
                "Cannot insert an Attr node.",
            ));
        }
    };
    if sc_node == new_id {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Cannot insert a node into itself.",
        ));
    }
    let sc_type = with_state(|s| s.page.node_type(sc_node));
    if matches!(sc_type, 7 | 8 | 10) {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Range start node cannot contain inserted nodes.",
        ));
    }
    if sc_type == 3 && with_state(|s| s.page.parent_node(sc_node).is_none()) {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Range start text node has no parent.",
        ));
    }
    with_state_mut(|s| {
        if s.page.node_type(sc_node) == 3 {
            if let Some(parent) = s.page.parent_node(sc_node) {
                let idx = node_child_index(&s.page, parent, sc_node);
                let reference = s.page.child_nodes(parent).get(idx + 1).copied();
                let _ = s.page.insert_before(parent, new_id, reference);
            }
        } else {
            let kids = s.page.child_nodes(sc_node);
            let reference = kids.get(so).copied();
            let _ = s.page.insert_before(sc_node, new_id, reference);
        }
    });
    Ok(Value::UNDEFINED)
}

fn range_surround_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let new_parent = unwrap_range_node(vm, host, arg(args, 0))?;
    let new_id = match new_parent {
        RangeNode::Attr(_) => {
            return Err(throw_dom_exception(
                vm,
                host,
                "InvalidNodeTypeError",
                "Cannot surround contents with an Attr node.",
            ));
        }
        RangeNode::Node(n) => {
            let ty = with_state(|s| s.page.node_type(n));
            if matches!(ty, 9 | 10 | 11) {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "InvalidNodeTypeError",
                    "Cannot surround contents with this node type.",
                ));
            }
            n
        }
    };
    let (sc, _, ec, _) = range_bounds(vm, host, obj)?;
    if matches!(sc, RangeNode::Attr(_)) || matches!(ec, RangeNode::Attr(_)) {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Cannot insert into an Attr node.",
        ));
    }
    if let (RangeNode::Node(sn), RangeNode::Node(en)) = (sc, ec)
        && with_state(|s| {
            let page = &s.page;
            let Some(common) = range_common_ancestor_light(page, sn, en) else {
                return false;
            };
            for start in [sn, en] {
                let mut cur = Some(start);
                while let Some(n) = cur {
                    if n == common {
                        break;
                    }
                    if page.node_type(n) != 3 {
                        return true;
                    }
                    cur = light_parent_node(page, n);
                }
            }
            false
        })
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "A non-Text node is partially contained in the range.",
        ));
    }
    let frag_val = range_extract_contents(vm, host, this, args)?;
    let kids = with_state(|s| s.page.child_nodes(new_id));
    for k in kids {
        let _ = with_state_mut(|s| s.page.remove_child(new_id, k));
    }
    let np_val = wrap_node_value(vm, new_id);
    range_insert_node(vm, host, this, &[np_val])?;
    if let Some(frag_node) = WaveWindState::unwrap_node(vm, frag_val) {
        let frag_kids = with_state(|s| s.page.child_nodes(frag_node));
        for k in frag_kids {
            let _ = with_state_mut(|s| s.page.remove_child(frag_node, k));
            let _ = with_state_mut(|s| s.page.append_child(new_id, k));
        }
    }
    let np_val = wrap_node_value(vm, new_id);
    range_select_node(vm, host, this, &[np_val])?;
    Ok(Value::UNDEFINED)
}

fn range_create_contextual_fragment(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let html = arg_string(vm, host, args, 0)?;
    let frag = with_state_mut(|s| {
        s.page
            .doc
            .parse_fragment(&html, LocalName::from("body"), NamespaceId::Html, false)
    });
    Ok(wrap_node_value(vm, frag))
}

fn range_compare_boundary_points(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let how_num = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    let how = webidl_unsigned_short(how_num);
    if how > 3 {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "Invalid comparison method.",
        ));
    }
    let other = arg(args, 1)
        .as_object()
        .ok_or_else(|| type_error("Parameter is not a Range"))?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let (osc, oso, oec, oeo) = range_bounds(vm, host, other)?;
    if !range_nodes_same_root(vm, host, sc, osc) {
        return Err(throw_dom_exception(
            vm,
            host,
            "WrongDocumentError",
            "The two ranges are not in the same tree.",
        ));
    }
    let (a_node, a_off, b_node, b_off) = match how {
        0 => (sc, so, osc, oso),
        1 => (ec, eo, osc, oso),
        2 => (ec, eo, oec, oeo),
        _ => (sc, so, oec, oeo),
    };
    let cmp = range_compare_points(vm, host, a_node, a_off, b_node, b_off);
    Ok(Value::from_i32(cmp))
}

fn range_compare_point(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let offset = range_arg_offset(vm, host, args, 1);
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if !range_nodes_same_root(vm, host, sc, node) {
        return Err(throw_dom_exception(
            vm,
            host,
            "WrongDocumentError",
            "The point is not in the same tree as the range.",
        ));
    }
    if range_node_type(vm, host, node) == 10 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Range boundary point cannot be a doctype.",
        ));
    }
    let len = range_node_length(vm, host, node)?;
    if offset > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Offset exceeds node length.",
        ));
    }
    let cmp = if range_compare_points(vm, host, node, offset, sc, so) < 0 {
        -1
    } else if range_compare_points(vm, host, node, offset, ec, eo) > 0 {
        1
    } else {
        0
    };
    Ok(Value::from_i32(cmp))
}

fn range_is_point_in_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let offset = range_arg_offset(vm, host, args, 1);
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if !range_nodes_same_root(vm, host, sc, node) {
        return Ok(Value::FALSE);
    }
    if range_node_type(vm, host, node) == 10 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Range boundary point cannot be a doctype.",
        ));
    }
    let len = range_node_length(vm, host, node)?;
    if offset > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Offset exceeds node length.",
        ));
    }
    let inside = range_compare_points(vm, host, node, offset, sc, so) >= 0
        && range_compare_points(vm, host, node, offset, ec, eo) <= 0;
    Ok(bool_val(inside))
}

fn range_intersects_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if !range_nodes_same_root(vm, host, sc, node) {
        return Ok(Value::FALSE);
    }
    let Some(parent) = range_node_parent(vm, host, node) else {
        return Ok(Value::TRUE);
    };
    let offset = range_node_index(vm, host, node);
    let before_end = range_compare_points(vm, host, parent, offset, ec, eo) < 0;
    let after_start = range_compare_points(vm, host, parent, offset + 1, sc, so) > 0;
    Ok(bool_val(before_end && after_start))
}

fn range_get_bounding_client_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let (x, y, w, h) = match (sc, ec) {
        (RangeNode::Node(sn), RangeNode::Node(en)) if !(sc == ec && so == eo) => {
            let rect = with_state_mut(|s| s.page.bounding_client_rect(sn));
            let _ = en;
            (
                f64::from(rect.x),
                f64::from(rect.y),
                f64::from(rect.width),
                f64::from(rect.height),
            )
        }
        _ => (0.0, 0.0, 0.0, 0.0),
    };
    Ok(make_dom_rect(vm, host, x, y, w, h))
}

fn range_get_client_rects(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let rect = range_get_bounding_client_rect(vm, host, this, args)?;
    let _ = rect;
    Ok(make_js_array(vm, host, &[], None))
}

fn range_detach(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn range_char_data_this(vm: &Vm, this: Value) -> Option<NodeId> {
    let node = WaveWindState::unwrap_node(vm, this)?;
    let ty = with_state(|s| s.page.node_type(node));
    is_char_data_type(ty).then_some(node)
}

fn range_node_len_now(node: NodeId) -> usize {
    with_state(|s| range_node_length_light(&s.page, node))
}

fn char_data_get_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    call_original_method(vm, host, this, args, "origCharDataGet")
}

fn char_data_set_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let result = call_original_method(vm, host, this, args, "origCharDataSet")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        range_live_replace_data(vm, host, node, 0, old_len, new_len);
    }
    Ok(result)
}

fn node_text_content_get_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    call_original_method(vm, host, this, args, "origNodeTextContentGet")
}

fn node_text_content_set_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let result = call_original_method(vm, host, this, args, "origNodeTextContentSet")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        range_live_replace_data(vm, host, node, 0, old_len, new_len);
    }
    Ok(result)
}

fn node_node_value_get_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    call_original_method(vm, host, this, args, "origNodeValueGet")
}

fn node_node_value_set_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let result = call_original_method(vm, host, this, args, "origNodeValueSet")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        range_live_replace_data(vm, host, node, 0, old_len, new_len);
    }
    Ok(result)
}

fn char_data_append_data_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let result = call_original_method(vm, host, this, args, "origCharAppendData")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        let added = new_len.saturating_sub(old_len);
        range_live_replace_data(vm, host, node, old_len, 0, added);
    }
    Ok(result)
}

fn char_data_insert_data_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let offset_num = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    let offset = webidl_unsigned_long(offset_num) as usize;
    let result = call_original_method(vm, host, this, args, "origCharInsertData")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        let added = new_len.saturating_sub(old_len);
        range_live_replace_data(vm, host, node, offset, 0, added);
    }
    Ok(result)
}

fn char_data_delete_data_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let offset_num = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    let count_num = value_to_number(vm, host, arg(args, 1)).unwrap_or(0.0);
    let offset = webidl_unsigned_long(offset_num) as usize;
    let count = webidl_unsigned_long(count_num) as usize;
    let result = call_original_method(vm, host, this, args, "origCharDeleteData")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let clamped = count.min(old_len.saturating_sub(offset));
        range_live_replace_data(vm, host, node, offset, clamped, 0);
    }
    Ok(result)
}

fn char_data_replace_data_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let offset_num = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    let count_num = value_to_number(vm, host, arg(args, 1)).unwrap_or(0.0);
    let offset = webidl_unsigned_long(offset_num) as usize;
    let count = webidl_unsigned_long(count_num) as usize;
    let result = call_original_method(vm, host, this, args, "origCharReplaceData")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        let clamped = count.min(old_len.saturating_sub(offset));
        let replacement_len = new_len.saturating_add(clamped).saturating_sub(old_len);
        range_live_replace_data(vm, host, node, offset, clamped, replacement_len);
    }
    Ok(result)
}

fn char_data_split_text_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).filter(|&n| with_state(|s| s.page.node_type(n) == 3));
    let old_len = node.map(range_node_len_now);
    let parent_info = node.and_then(|n| {
        with_state(|s| {
            let parent = light_parent_node(&s.page, n)?;
            let index = node_child_index(&s.page, parent, n);
            Some((parent, index))
        })
    });
    let result = call_original_method(vm, host, this, args, "origCharSplitText")?;
    if let (Some(old_node), Some(old_len)) = (node, old_len)
        && let Some(new_node) = WaveWindState::unwrap_node(vm, result)
    {
        let offset = range_node_len_now(old_node);
        range_live_split_text(vm, host, old_node, old_len, offset, parent_info, new_node);
    }
    Ok(result)
}

fn install_character_data_range_overrides(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if let Some(character_data) = proto_of_global(vm, host, "CharacterData").ok().flatten() {
        let key = str_value(vm, "data");
        if let Ok(Some(desc)) =
            get_own_property_desc(vm, host, Value::from_object(character_data), key)
            && let (Some(getter), Some(setter)) = (desc.get, desc.set)
        {
            let _ = registry_set(vm, host, "origCharDataGet", getter);
            let _ = registry_set(vm, host, "origCharDataSet", setter);
            install_accessor(
                vm,
                host,
                character_data,
                "data",
                Some(char_data_get_override),
                Some(char_data_set_override),
            );
        }
        for (orig_key, name, wrapper) in [
            (
                "origCharAppendData",
                "appendData",
                char_data_append_data_override as NativeFnPtr,
            ),
            (
                "origCharInsertData",
                "insertData",
                char_data_insert_data_override as NativeFnPtr,
            ),
            (
                "origCharDeleteData",
                "deleteData",
                char_data_delete_data_override as NativeFnPtr,
            ),
            (
                "origCharReplaceData",
                "replaceData",
                char_data_replace_data_override as NativeFnPtr,
            ),
            (
                "origCharSplitText",
                "splitText",
                char_data_split_text_override as NativeFnPtr,
            ),
        ] {
            if let Ok(original) = get_prop_named(vm, host, Value::from_object(character_data), name)
            {
                let _ = registry_set(vm, host, orig_key, original);
                install_method(vm, host, character_data, name, wrapper);
            }
        }
    }
    if let Some(node_proto) = proto_of_global(vm, host, "Node").ok().flatten() {
        for (name, get_key, set_key, get_wrapper, set_wrapper) in [
            (
                "textContent",
                "origNodeTextContentGet",
                "origNodeTextContentSet",
                node_text_content_get_override as NativeFnPtr,
                node_text_content_set_override as NativeFnPtr,
            ),
            (
                "nodeValue",
                "origNodeValueGet",
                "origNodeValueSet",
                node_node_value_get_override as NativeFnPtr,
                node_node_value_set_override as NativeFnPtr,
            ),
        ] {
            let key = str_value(vm, name);
            if let Ok(Some(desc)) =
                get_own_property_desc(vm, host, Value::from_object(node_proto), key)
                && let (Some(getter), Some(setter)) = (desc.get, desc.set)
            {
                let _ = registry_set(vm, host, get_key, getter);
                let _ = registry_set(vm, host, set_key, setter);
                install_accessor(
                    vm,
                    host,
                    node_proto,
                    name,
                    Some(get_wrapper),
                    Some(set_wrapper),
                );
            }
        }
    }
}

fn install_range(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.range = Some(proto));
    let ctor = install_ctor(vm, host, "Range", proto, range_ctor);
    let tag = str_value(vm, "Range");
    install_symbol_data(vm, host, proto, "toStringTag", tag);
    install_accessor(
        vm,
        host,
        proto,
        "startContainer",
        Some(range_start_container_getter),
        Some(range_start_container_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "startOffset",
        Some(range_start_offset_getter),
        Some(range_start_offset_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "endContainer",
        Some(range_end_container_getter),
        Some(range_end_container_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "endOffset",
        Some(range_end_offset_getter),
        Some(range_end_offset_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "collapsed",
        Some(range_collapsed_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "commonAncestorContainer",
        Some(range_common_ancestor_getter),
        None,
    );
    install_method(vm, host, proto, "setStart", range_set_start);
    install_method(vm, host, proto, "setEnd", range_set_end);
    install_method(vm, host, proto, "setStartBefore", range_set_start_before);
    install_method(vm, host, proto, "setStartAfter", range_set_start_after);
    install_method(vm, host, proto, "setEndBefore", range_set_end_before);
    install_method(vm, host, proto, "setEndAfter", range_set_end_after);
    install_method(vm, host, proto, "selectNode", range_select_node);
    install_method(
        vm,
        host,
        proto,
        "selectNodeContents",
        range_select_node_contents,
    );
    install_method(vm, host, proto, "collapse", range_collapse);
    install_method(vm, host, proto, "cloneRange", range_clone_range);
    install_method(vm, host, proto, "toString", range_to_string);
    install_method(vm, host, proto, "cloneContents", range_clone_contents);
    install_method(vm, host, proto, "extractContents", range_extract_contents);
    install_method(vm, host, proto, "deleteContents", range_delete_contents);
    install_method(vm, host, proto, "insertNode", range_insert_node);
    install_method(vm, host, proto, "surroundContents", range_surround_contents);
    install_method(vm, host, proto, "detach", range_detach);
    install_method(
        vm,
        host,
        proto,
        "createContextualFragment",
        range_create_contextual_fragment,
    );
    install_method(
        vm,
        host,
        proto,
        "compareBoundaryPoints",
        range_compare_boundary_points,
    );
    install_method(vm, host, proto, "comparePoint", range_compare_point);
    install_method(vm, host, proto, "isPointInRange", range_is_point_in_range);
    install_method(vm, host, proto, "intersectsNode", range_intersects_node);
    install_method(
        vm,
        host,
        proto,
        "getBoundingClientRect",
        range_get_bounding_client_rect,
    );
    install_method(vm, host, proto, "getClientRects", range_get_client_rects);
    for (name, value) in [
        ("START_TO_START", 0),
        ("START_TO_END", 1),
        ("END_TO_END", 2),
        ("END_TO_START", 3),
    ] {
        install_data(
            vm,
            host,
            ctor,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            proto,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }
    install_character_data_range_overrides(vm, host);
}

// Selection

fn selection_ranges_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Value, JsError> {
    let value = get_hidden(vm, host, obj, "__ks_ranges")?;
    if value.is_object() {
        return Ok(value);
    }
    let array = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_ranges", array)?;
    Ok(array)
}

fn selection_set_ranges(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    ranges: Vec<Value>,
) -> Result<(), JsError> {
    let array = make_js_array(vm, host, &ranges, None);
    set_hidden(vm, host, obj, "__ks_ranges", array)
}

pub fn get_selection(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    if let Some(id) = with_state(|s| s.selection_obj) {
        return Value::from_object(id);
    }
    let proto = match with_state(|s| s.protos.selection) {
        Some(p) => Some(p),
        None => match proto_of_global(vm, host, "Selection") {
            Ok(p) => {
                with_state_mut(|s| s.protos.selection = p);
                p
            }
            Err(_) => None,
        },
    };
    let obj = new_object_with_proto(vm, proto);
    let ranges = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_ranges", ranges);
    with_state_mut(|s| s.selection_obj = Some(obj));
    Value::from_object(obj)
}

fn selection_range_count_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    Ok(Value::from_u32(array_len(vm, host, ranges) as u32))
}

fn selection_add_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let range = arg(args, 0);
    let ranges = selection_ranges_array(vm, host, obj)?;
    let len = array_len(vm, host, ranges);
    set_element(vm, host, ranges, Value::from_i32(len as i32), range, false)?;
    Ok(Value::UNDEFINED)
}

fn selection_remove_all_ranges(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    selection_set_ranges(vm, host, obj, Vec::new())?;
    Ok(Value::UNDEFINED)
}

fn selection_get_range_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let index = value_to_number(vm, host, arg(args, 0))
        .unwrap_or(0.0)
        .max(0.0) as i32;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if index >= array_len(vm, host, ranges) as i32 {
        return Err(type_error("IndexSizeError"));
    }
    get_element(vm, host, ranges, Value::from_i32(index))
}

fn selection_collapse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node_val = arg(args, 0);
    if node_val.is_null() {
        return selection_set_ranges(vm, host, obj, Vec::new()).map(|_| Value::UNDEFINED);
    }
    let node = unwrap_range_node(vm, host, node_val)?;
    let offset = range_arg_offset(vm, host, args, 1) as u32;
    let range = create_range_impl(vm, host)?;
    set_hidden_range_node(vm, host, range, "__ks_start_container", node)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_start_offset",
        Value::from_u32(offset),
    )?;
    set_hidden_range_node(vm, host, range, "__ks_end_container", node)?;
    set_hidden(vm, host, range, "__ks_end_offset", Value::from_u32(offset))?;
    selection_set_ranges(vm, host, obj, vec![Value::from_object(range)])?;
    Ok(Value::UNDEFINED)
}

fn selection_collapse_to_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::UNDEFINED);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let (sc, so, _, _) = range_bounds(vm, host, range_id)?;
    set_hidden_range_node(vm, host, range_id, "__ks_end_container", sc)?;
    set_hidden(
        vm,
        host,
        range_id,
        "__ks_end_offset",
        Value::from_u32(so as u32),
    )?;
    Ok(Value::UNDEFINED)
}

fn selection_collapse_to_end(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::UNDEFINED);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let (_, _, ec, eo) = range_bounds(vm, host, range_id)?;
    set_hidden_range_node(vm, host, range_id, "__ks_start_container", ec)?;
    set_hidden(
        vm,
        host,
        range_id,
        "__ks_start_offset",
        Value::from_u32(eo as u32),
    )?;
    Ok(Value::UNDEFINED)
}

fn selection_extend(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let offset = range_arg_offset(vm, host, args, 1) as u32;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        let range = create_range_impl(vm, host)?;
        set_hidden_range_node(vm, host, range, "__ks_start_container", node)?;
        set_hidden(
            vm,
            host,
            range,
            "__ks_start_offset",
            Value::from_u32(offset),
        )?;
        set_hidden_range_node(vm, host, range, "__ks_end_container", node)?;
        set_hidden(vm, host, range, "__ks_end_offset", Value::from_u32(offset))?;
        selection_set_ranges(vm, host, obj, vec![Value::from_object(range)])?;
        return Ok(Value::UNDEFINED);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    if let Some(range_id) = range.as_object() {
        set_hidden_range_node(vm, host, range_id, "__ks_end_container", node)?;
        set_hidden(
            vm,
            host,
            range_id,
            "__ks_end_offset",
            Value::from_u32(offset),
        )?;
    }
    Ok(Value::UNDEFINED)
}

fn selection_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(str_value(vm, ""));
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(str_value(vm, ""));
    };
    let text = range_text_value(vm, host, range_id)?;
    Ok(str_value(vm, &text))
}

fn selection_contains_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::FALSE);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::FALSE);
    };
    let (sc, so, ec, eo) = range_bounds(vm, host, range_id)?;
    if !range_nodes_same_root(vm, host, sc, node) {
        return Ok(Value::FALSE);
    }
    let len = range_node_length(vm, host, node)?;
    let inside = range_compare_points(vm, host, sc, so, node, 0) <= 0
        && range_compare_points(vm, host, node, len, ec, eo) <= 0;
    Ok(bool_val(inside))
}

fn selection_select_all_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let end = range_node_length(vm, host, node)?;
    let range = create_range_impl(vm, host)?;
    set_hidden_range_node(vm, host, range, "__ks_start_container", node)?;
    set_hidden(vm, host, range, "__ks_start_offset", Value::from_i32(0))?;
    set_hidden_range_node(vm, host, range, "__ks_end_container", node)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_end_offset",
        Value::from_u32(end as u32),
    )?;
    selection_set_ranges(vm, host, obj, vec![Value::from_object(range)])?;
    Ok(Value::UNDEFINED)
}

fn selection_delete_from_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) > 0 {
        let range = get_element(vm, host, ranges, Value::from_i32(0))?;
        if let Some(range_id) = range.as_object() {
            range_collapse(vm, host, Value::from_object(range_id), &[Value::TRUE])?;
        }
    }
    Ok(Value::UNDEFINED)
}

fn selection_is_collapsed_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::TRUE);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::TRUE);
    };
    let (sc, so, ec, eo) = range_bounds(vm, host, range_id)?;
    Ok(bool_val(sc == ec && so == eo))
}

fn selection_type_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(str_value(vm, "None"));
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(str_value(vm, "None"));
    };
    let (sc, so, ec, eo) = range_bounds(vm, host, range_id)?;
    if sc == ec && so == eo {
        Ok(str_value(vm, "Caret"))
    } else {
        Ok(str_value(vm, "Range"))
    }
}

fn selection_anchor_node_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::NULL);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::NULL);
    };
    let node = get_hidden_range_node(vm, host, range_id, "__ks_start_container")?;
    Ok(range_node_value(vm, node))
}

fn selection_anchor_offset_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::from_i32(0));
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::from_i32(0));
    };
    Ok(Value::from_u32(
        get_hidden_usize(vm, host, range_id, "__ks_start_offset")? as u32,
    ))
}

fn selection_focus_node_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::NULL);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::NULL);
    };
    let node = get_hidden_range_node(vm, host, range_id, "__ks_end_container")?;
    Ok(range_node_value(vm, node))
}

fn selection_focus_offset_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::from_i32(0));
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::from_i32(0));
    };
    Ok(Value::from_u32(
        get_hidden_usize(vm, host, range_id, "__ks_end_offset")? as u32,
    ))
}

fn selection_set_base_and_extent(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let anchor = unwrap_range_node(vm, host, arg(args, 0))?;
    let anchor_offset = range_arg_offset(vm, host, args, 1) as u32;
    let focus = unwrap_range_node(vm, host, arg(args, 2))?;
    let focus_offset = range_arg_offset(vm, host, args, 3) as u32;
    let (focus, focus_offset) = if range_nodes_same_root(vm, host, anchor, focus) {
        (focus, focus_offset)
    } else {
        (anchor, anchor_offset)
    };
    let range = create_range_impl(vm, host)?;
    set_hidden_range_node(vm, host, range, "__ks_start_container", anchor)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_start_offset",
        Value::from_u32(anchor_offset),
    )?;
    set_hidden_range_node(vm, host, range, "__ks_end_container", focus)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_end_offset",
        Value::from_u32(focus_offset),
    )?;
    selection_set_ranges(vm, host, obj, vec![Value::from_object(range)])?;
    Ok(Value::UNDEFINED)
}

fn selection_modify(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn install_selection(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.selection = Some(proto));
    install_ctor(vm, host, "Selection", proto, illegal_constructor);
    let tag = str_value(vm, "Selection");
    install_symbol_data(vm, host, proto, "toStringTag", tag);
    install_accessor(
        vm,
        host,
        proto,
        "rangeCount",
        Some(selection_range_count_getter),
        None,
    );
    install_method(vm, host, proto, "addRange", selection_add_range);
    install_method(
        vm,
        host,
        proto,
        "removeAllRanges",
        selection_remove_all_ranges,
    );
    install_method(vm, host, proto, "getRangeAt", selection_get_range_at);
    install_method(vm, host, proto, "collapse", selection_collapse);
    install_method(
        vm,
        host,
        proto,
        "collapseToStart",
        selection_collapse_to_start,
    );
    install_method(vm, host, proto, "collapseToEnd", selection_collapse_to_end);
    install_method(vm, host, proto, "extend", selection_extend);
    install_method(vm, host, proto, "toString", selection_to_string);
    install_method(vm, host, proto, "containsNode", selection_contains_node);
    install_method(
        vm,
        host,
        proto,
        "selectAllChildren",
        selection_select_all_children,
    );
    install_method(
        vm,
        host,
        proto,
        "deleteFromDocument",
        selection_delete_from_document,
    );
    install_accessor(
        vm,
        host,
        proto,
        "isCollapsed",
        Some(selection_is_collapsed_getter),
        None,
    );
    install_accessor(vm, host, proto, "type", Some(selection_type_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "anchorNode",
        Some(selection_anchor_node_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "anchorOffset",
        Some(selection_anchor_offset_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "focusNode",
        Some(selection_focus_node_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "focusOffset",
        Some(selection_focus_offset_getter),
        None,
    );
    install_method(
        vm,
        host,
        proto,
        "setBaseAndExtent",
        selection_set_base_and_extent,
    );
    install_method(vm, host, proto, "modify", selection_modify);
}

// TreeWalker and NodeFilter

fn node_filter_bit(node_type: u16) -> u32 {
    match node_type {
        1 => 1,
        2 => 2,
        3 => 4,
        4 => 8,
        7 => 0x40,
        8 => 0x80,
        9 => 0x100,
        10 => 0x200,
        11 => 0x400,
        _ => 0,
    }
}

fn tw_filter_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    what: u32,
    filter: Value,
    active_obj: Option<ObjectId>,
) -> Result<u8, JsError> {
    let node_type = with_state(|s| s.page.node_type(node));
    let bit = node_filter_bit(node_type);
    if what & bit == 0 {
        return Ok(3);
    }
    if filter.is_undefined() || filter.is_null() {
        return Ok(1);
    }
    if let Some(obj) = active_obj {
        let active = get_hidden(vm, host, obj, "__ks_active")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false);
        if active {
            return Err(throw_dom_exception(
                vm,
                host,
                "InvalidStateError",
                "The filter is already active.",
            ));
        }
        set_hidden(vm, host, obj, "__ks_active", Value::TRUE)?;
    }
    let clear_active = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>| {
        if let Some(obj) = active_obj {
            let _ = set_hidden(vm, host, obj, "__ks_active", Value::FALSE);
        }
    };
    let node_val = wrap_node_value(vm, node);
    let (func, this_val) = if is_callable(vm, filter) {
        (filter, Value::UNDEFINED)
    } else if filter.is_object() {
        let accept = match get_prop_named(vm, host, filter, "acceptNode") {
            Ok(v) => v,
            Err(err) => {
                clear_active(vm, host);
                return Err(err);
            }
        };
        if !is_callable(vm, accept) {
            clear_active(vm, host);
            return Err(type_error("NodeFilter.acceptNode is not callable"));
        }
        (accept, filter)
    } else {
        clear_active(vm, host);
        return Err(type_error("NodeFilter is not callable"));
    };
    let result = vm.call_value(func, this_val, &[node_val], host);
    clear_active(vm, host);
    let result = result?;
    let code = if let Some(i) = result.as_i32() {
        i
    } else if let Some(f) = result.as_f64() {
        f as i32
    } else {
        1
    };
    Ok(match code {
        2 => 2,
        3 => 3,
        _ => 1,
    })
}

fn tw_accept(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    node: NodeId,
    what: u32,
    filter: Value,
) -> Result<u8, JsError> {
    tw_filter_node(vm, host, node, what, filter, Some(obj))
}

fn tw_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<(NodeId, NodeId, u32, Value), JsError> {
    let root = get_hidden_node(vm, host, obj, "__ks_root")?;
    let current = get_hidden_node(vm, host, obj, "__ks_current")?;
    let what_val = get_hidden(vm, host, obj, "__ks_what")?;
    let what = if let Some(i) = what_val.as_i32() {
        i as u32
    } else if let Some(f) = what_val.as_f64() {
        f as u32
    } else {
        0xFFFF_FFFF
    };
    let filter = get_hidden(vm, host, obj, "__ks_filter")?;
    Ok((root, current, what, filter))
}

pub fn create_tree_walker(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root: NodeId,
    what_to_show: u32,
    filter: Value,
) -> Value {
    let proto = match with_state(|s| s.protos.tree_walker) {
        Some(p) => Some(p),
        None => match proto_of_global(vm, host, "TreeWalker") {
            Ok(p) => {
                with_state_mut(|s| s.protos.tree_walker = p);
                p
            }
            Err(_) => None,
        },
    };
    let obj = new_object_with_proto(vm, proto);
    let _ = set_hidden(vm, host, obj, "__ks_root", Value::from_u32(root.raw()));
    let _ = set_hidden(vm, host, obj, "__ks_current", Value::from_u32(root.raw()));
    let _ = set_hidden(vm, host, obj, "__ks_what", Value::from_u32(what_to_show));
    let _ = set_hidden(vm, host, obj, "__ks_filter", filter);
    let _ = set_hidden(vm, host, obj, "__ks_active", Value::FALSE);
    Value::from_object(obj)
}

fn tw_root_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_node(vm, host, obj, "__ks_root")?;
    Ok(wrap_node_value(vm, node))
}

fn tw_current_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_node(vm, host, obj, "__ks_current")?;
    Ok(wrap_node_value(vm, node))
}

fn tw_current_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_node_arg(vm, arg(args, 0))?;
    set_hidden_node(vm, host, obj, "__ks_current", node)?;
    Ok(Value::UNDEFINED)
}

fn tw_what_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_what")?;
    if value.is_undefined() {
        Ok(Value::from_number(f64::from(u32::MAX)))
    } else {
        Ok(value)
    }
}

fn tw_filter_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_filter")?;
    if value.is_undefined() || value.is_null() {
        Ok(Value::NULL)
    } else {
        Ok(value)
    }
}

fn tw_parent_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (root, current, what, filter) = tw_parts(vm, host, obj)?;
    let mut cur = current;
    while cur != root {
        let Some(parent) = with_state(|s| s.page.parent_node(cur)) else {
            break;
        };
        cur = parent;
        if tw_accept(vm, host, obj, cur, what, filter)? == 1 {
            set_hidden_node(vm, host, obj, "__ks_current", cur)?;
            return Ok(wrap_node_value(vm, cur));
        }
    }
    Ok(Value::NULL)
}

fn tw_traverse_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    first: bool,
) -> Result<Value, JsError> {
    let (root, current, what, filter) = tw_parts(vm, host, obj)?;
    let start_current = current;
    let mut node = with_state(|s| {
        if first {
            s.page.first_child(start_current)
        } else {
            s.page.last_child(start_current)
        }
    });
    while let Some(n) = node {
        let result = tw_accept(vm, host, obj, n, what, filter)?;
        if result == 1 {
            set_hidden_node(vm, host, obj, "__ks_current", n)?;
            return Ok(wrap_node_value(vm, n));
        }
        if result == 3 {
            let child = with_state(|s| {
                if first {
                    s.page.first_child(n)
                } else {
                    s.page.last_child(n)
                }
            });
            if let Some(c) = child {
                node = Some(c);
                continue;
            }
        }
        let mut cur = n;
        let mut next = None;
        loop {
            let sibling = with_state(|s| {
                if first {
                    s.page.next_sibling(cur)
                } else {
                    s.page.prev_sibling(cur)
                }
            });
            if let Some(s) = sibling {
                next = Some(s);
                break;
            }
            let parent = with_state(|s| s.page.parent_node(cur));
            let Some(p) = parent else {
                return Ok(Value::NULL);
            };
            if p == root || p == start_current {
                return Ok(Value::NULL);
            }
            cur = p;
        }
        node = next;
    }
    Ok(Value::NULL)
}

fn tw_first_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    tw_traverse_children(vm, host, obj, true)
}

fn tw_last_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    tw_traverse_children(vm, host, obj, false)
}

fn tw_traverse_siblings(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    next: bool,
) -> Result<Value, JsError> {
    let (root, current, what, filter) = tw_parts(vm, host, obj)?;
    let mut node = current;
    if node == root {
        return Ok(Value::NULL);
    }
    loop {
        let mut sibling = with_state(|s| {
            if next {
                s.page.next_sibling(node)
            } else {
                s.page.prev_sibling(node)
            }
        });
        while let Some(s) = sibling {
            node = s;
            let result = tw_accept(vm, host, obj, node, what, filter)?;
            if result == 1 {
                set_hidden_node(vm, host, obj, "__ks_current", node)?;
                return Ok(wrap_node_value(vm, node));
            }
            let child = with_state(|s| {
                if next {
                    s.page.first_child(node)
                } else {
                    s.page.last_child(node)
                }
            });
            sibling = if result == 2 || child.is_none() {
                with_state(|s| {
                    if next {
                        s.page.next_sibling(node)
                    } else {
                        s.page.prev_sibling(node)
                    }
                })
            } else {
                child
            };
        }
        let parent = with_state(|s| s.page.parent_node(node));
        let Some(p) = parent else {
            return Ok(Value::NULL);
        };
        node = p;
        if node == root {
            return Ok(Value::NULL);
        }
        if tw_accept(vm, host, obj, node, what, filter)? == 1 {
            return Ok(Value::NULL);
        }
    }
}

fn tw_next_sibling(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    tw_traverse_siblings(vm, host, obj, true)
}

fn tw_previous_sibling(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    tw_traverse_siblings(vm, host, obj, false)
}

fn tw_next_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (root, current, what, filter) = tw_parts(vm, host, obj)?;
    let mut node = current;
    let mut result = 1u8;
    loop {
        while result != 2 {
            let child = with_state(|s| s.page.first_child(node));
            let Some(c) = child else {
                break;
            };
            node = c;
            result = tw_accept(vm, host, obj, node, what, filter)?;
            if result == 1 {
                set_hidden_node(vm, host, obj, "__ks_current", node)?;
                return Ok(wrap_node_value(vm, node));
            }
        }
        let mut temporary = Some(node);
        let mut sibling = None;
        while let Some(t) = temporary {
            if t == root {
                return Ok(Value::NULL);
            }
            sibling = with_state(|s| s.page.next_sibling(t));
            if sibling.is_some() {
                break;
            }
            temporary = with_state(|s| s.page.parent_node(t));
        }
        let Some(s) = sibling else {
            return Ok(Value::NULL);
        };
        node = s;
        result = tw_accept(vm, host, obj, node, what, filter)?;
        if result == 1 {
            set_hidden_node(vm, host, obj, "__ks_current", node)?;
            return Ok(wrap_node_value(vm, node));
        }
    }
}

fn tw_previous_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (root, current, what, filter) = tw_parts(vm, host, obj)?;
    let mut node = current;
    while node != root {
        let mut sibling = with_state(|s| s.page.prev_sibling(node));
        while let Some(s) = sibling {
            node = s;
            let mut result = tw_accept(vm, host, obj, node, what, filter)?;
            while result != 2 {
                let child = with_state(|s| s.page.last_child(node));
                let Some(c) = child else {
                    break;
                };
                node = c;
                result = tw_accept(vm, host, obj, node, what, filter)?;
            }
            if result == 1 {
                set_hidden_node(vm, host, obj, "__ks_current", node)?;
                return Ok(wrap_node_value(vm, node));
            }
            sibling = with_state(|s| s.page.prev_sibling(node));
        }
        if node == root {
            return Ok(Value::NULL);
        }
        let parent = with_state(|s| s.page.parent_node(node));
        let Some(p) = parent else {
            return Ok(Value::NULL);
        };
        node = p;
        if tw_accept(vm, host, obj, node, what, filter)? == 1 {
            set_hidden_node(vm, host, obj, "__ks_current", node)?;
            return Ok(wrap_node_value(vm, node));
        }
    }
    Ok(Value::NULL)
}

fn node_iterator_register(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iter: ObjectId) {
    if let Ok(existing) = registry_get(vm, host, "nodeIterators") {
        if existing.is_object() {
            let len = array_len(vm, host, existing);
            let _ = set_element(
                vm,
                host,
                existing,
                Value::from_i32(len as i32),
                Value::from_object(iter),
                false,
            );
            return;
        }
    }
    let value = Value::from_object(iter);
    let array = make_js_array(vm, host, &[value], None);
    let _ = registry_set(vm, host, "nodeIterators", array);
}

fn doc_create_node_iterator_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let root = unwrap_node_arg(vm, arg(args, 0))?;
    let what = if args.get(1).is_none_or(|v| v.is_undefined()) {
        u32::MAX
    } else {
        let n = value_to_number(vm, host, arg(args, 1)).unwrap_or(0.0);
        if n.is_finite() { n.trunc() as u32 } else { 0 }
    };
    let filter = arg(args, 2);
    let proto = match registry_get(vm, host, "nodeIteratorProto") {
        Ok(v) => v.as_object(),
        Err(_) => None,
    };
    let obj = new_object_with_proto(vm, proto);
    define_hidden(vm, host, obj, "__ks_root", Value::from_u32(root.raw()));
    define_hidden(vm, host, obj, "__ks_what", Value::from_u32(what));
    define_hidden(vm, host, obj, "__ks_filter", filter);
    define_hidden(vm, host, obj, "__ks_reference", Value::from_u32(root.raw()));
    define_hidden(vm, host, obj, "__ks_pointer_before", Value::TRUE);
    define_hidden(vm, host, obj, "__ks_candidate", Value::NULL);
    define_hidden(vm, host, obj, "__ks_candidate_before", Value::TRUE);
    define_hidden(vm, host, obj, "__ks_active", Value::FALSE);
    node_iterator_register(vm, host, obj);
    Ok(Value::from_object(obj))
}

fn ni_root_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_node(vm, host, obj, "__ks_root")?;
    Ok(wrap_node_value(vm, node))
}

fn ni_reference_node_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_node(vm, host, obj, "__ks_reference")?;
    Ok(wrap_node_value(vm, node))
}

fn ni_pointer_before_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_pointer_before")?;
    Ok(bool_val(to_bool(vm, value)))
}

fn ni_what_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_what")?;
    if value.is_undefined() {
        Ok(Value::from_number(f64::from(u32::MAX)))
    } else {
        Ok(value)
    }
}

fn ni_filter_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_filter")?;
    if value.is_undefined() || value.is_null() {
        Ok(Value::NULL)
    } else {
        Ok(value)
    }
}

fn ni_candidate_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Option<NodeId>, JsError> {
    let value = get_hidden(vm, host, obj, "__ks_candidate")?;
    if value.is_nullish() {
        return Ok(None);
    }
    let raw = if let Some(i) = value.as_i32() {
        i as u32
    } else if let Some(f) = value.as_f64() {
        f as u32
    } else {
        return Ok(None);
    };
    Ok(NodeId::from_raw(raw))
}

fn next_in_subtree(vm: &mut Vm, node: NodeId, root: NodeId) -> Option<NodeId> {
    with_state(|s| {
        if let Some(c) = s.page.first_child(node) {
            return Some(c);
        }
        let mut n = node;
        loop {
            if n == root {
                return None;
            }
            if let Some(sib) = s.page.next_sibling(n) {
                return Some(sib);
            }
            match s.page.parent_node(n) {
                Some(p) => n = p,
                None => return None,
            }
        }
    })
}

fn prev_in_subtree(vm: &mut Vm, node: NodeId, root: NodeId) -> Option<NodeId> {
    if node == root {
        return None;
    }
    with_state(|s| {
        if let Some(prev) = s.page.prev_sibling(node) {
            let mut n = prev;
            while let Some(last) = s.page.last_child(n) {
                n = last;
            }
            return Some(n);
        }
        s.page.parent_node(node)
    })
}

fn node_iterator_traverse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    next: bool,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let root = get_hidden_node(vm, host, obj, "__ks_root")?;
    let what_val = get_hidden(vm, host, obj, "__ks_what")?;
    let what = if let Some(i) = what_val.as_i32() {
        i as u32
    } else if let Some(f) = what_val.as_f64() {
        f as u32
    } else {
        u32::MAX
    };
    let filter = get_hidden(vm, host, obj, "__ks_filter")?;
    let mut cand_node = get_hidden_node(vm, host, obj, "__ks_reference")?;
    let mut cand_before = get_hidden(vm, host, obj, "__ks_pointer_before")
        .map(|v| to_bool(vm, v))
        .unwrap_or(true);
    loop {
        if next {
            if cand_before {
                cand_before = false;
            } else {
                let Some(following) = next_in_subtree(vm, cand_node, root) else {
                    set_hidden(vm, host, obj, "__ks_candidate", Value::NULL)?;
                    return Ok(Value::NULL);
                };
                cand_node = following;
                cand_before = false;
            }
        } else if cand_before {
            let Some(preceding) = prev_in_subtree(vm, cand_node, root) else {
                set_hidden(vm, host, obj, "__ks_candidate", Value::NULL)?;
                return Ok(Value::NULL);
            };
            cand_node = preceding;
            cand_before = true;
        } else {
            cand_before = true;
        }
        set_hidden_node(vm, host, obj, "__ks_candidate", cand_node)?;
        set_hidden(
            vm,
            host,
            obj,
            "__ks_candidate_before",
            bool_val(cand_before),
        )?;
        let result = match tw_filter_node(vm, host, cand_node, what, filter, Some(obj)) {
            Ok(r) => r,
            Err(err) => {
                let _ = set_hidden(vm, host, obj, "__ks_candidate", Value::NULL);
                return Err(err);
            }
        };
        if result == 1 {
            let final_node = ni_candidate_node(vm, host, obj)?.unwrap_or(cand_node);
            let final_before = get_hidden(vm, host, obj, "__ks_candidate_before")
                .map(|v| to_bool(vm, v))
                .unwrap_or(cand_before);
            set_hidden_node(vm, host, obj, "__ks_reference", final_node)?;
            set_hidden(vm, host, obj, "__ks_pointer_before", bool_val(final_before))?;
            return Ok(wrap_node_value(vm, cand_node));
        }
        if let Some(adjusted) = ni_candidate_node(vm, host, obj)? {
            cand_node = adjusted;
        }
        cand_before = get_hidden(vm, host, obj, "__ks_candidate_before")
            .map(|v| to_bool(vm, v))
            .unwrap_or(cand_before);
    }
}

fn ni_next_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    node_iterator_traverse(vm, host, this, true)
}

fn ni_previous_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    node_iterator_traverse(vm, host, this, false)
}

fn ni_detach(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn next_after_subtree_within(vm: &mut Vm, removed: NodeId, root: NodeId) -> Option<NodeId> {
    with_state(|s| {
        let mut n = removed;
        loop {
            if n == root {
                return None;
            }
            if let Some(sib) = s.page.next_sibling(n) {
                return Some(sib);
            }
            match s.page.parent_node(n) {
                Some(p) => n = p,
                None => return None,
            }
        }
    })
}

fn adjust_node_pointer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    removed: NodeId,
    root: NodeId,
    node: NodeId,
    before: bool,
) -> (NodeId, bool) {
    let (removed_is_ancestor, removed_ancestor_of_root) = with_state(|s| {
        (
            s.page.contains(removed, node),
            s.page.contains(removed, root),
        )
    });
    if !removed_is_ancestor || removed_ancestor_of_root {
        return (node, before);
    }
    if before {
        if let Some(next) = next_after_subtree_within(vm, removed, root) {
            return (next, true);
        }
    }
    let prev_sib = with_state(|s| s.page.prev_sibling(removed));
    let new_node = match prev_sib {
        Some(ps) => {
            let mut n = ps;
            while let Some(last) = with_state(|s| s.page.last_child(n)) {
                n = last;
            }
            n
        }
        None => with_state(|s| s.page.parent_node(removed)).unwrap_or(root),
    };
    let _ = host;
    (new_node, false)
}

fn node_iterator_pre_remove(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, removed: NodeId) {
    let Ok(iters_val) = registry_get(vm, host, "nodeIterators") else {
        return;
    };
    if !iters_val.is_object() {
        return;
    }
    let len = array_len(vm, host, iters_val);
    for i in 0..len {
        let Ok(iter_val) = get_element(vm, host, iters_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(iter) = iter_val.as_object() else {
            continue;
        };
        let Ok(root) = get_hidden_node(vm, host, iter, "__ks_root") else {
            continue;
        };
        if let Ok(reference) = get_hidden_node(vm, host, iter, "__ks_reference") {
            let before = get_hidden(vm, host, iter, "__ks_pointer_before")
                .map(|v| to_bool(vm, v))
                .unwrap_or(true);
            let (new_ref, new_before) =
                adjust_node_pointer(vm, host, removed, root, reference, before);
            let _ = set_hidden_node(vm, host, iter, "__ks_reference", new_ref);
            let _ = set_hidden(vm, host, iter, "__ks_pointer_before", bool_val(new_before));
        }
        if let Ok(Some(candidate)) = ni_candidate_node(vm, host, iter) {
            let before = get_hidden(vm, host, iter, "__ks_candidate_before")
                .map(|v| to_bool(vm, v))
                .unwrap_or(true);
            let (new_cand, new_before) =
                adjust_node_pointer(vm, host, removed, root, candidate, before);
            let _ = set_hidden_node(vm, host, iter, "__ks_candidate", new_cand);
            let _ = set_hidden(
                vm,
                host,
                iter,
                "__ks_candidate_before",
                bool_val(new_before),
            );
        }
    }
}

fn tw_detach(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn install_tree_walker(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.tree_walker = Some(proto));
    install_ctor(vm, host, "TreeWalker", proto, illegal_constructor);
    install_accessor(vm, host, proto, "root", Some(tw_root_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "currentNode",
        Some(tw_current_getter),
        Some(tw_current_setter),
    );
    install_accessor(vm, host, proto, "whatToShow", Some(tw_what_getter), None);
    install_accessor(vm, host, proto, "filter", Some(tw_filter_getter), None);
    install_method(vm, host, proto, "parentNode", tw_parent_node);
    install_method(vm, host, proto, "firstChild", tw_first_child);
    install_method(vm, host, proto, "lastChild", tw_last_child);
    install_method(vm, host, proto, "previousSibling", tw_previous_sibling);
    install_method(vm, host, proto, "nextSibling", tw_next_sibling);
    install_method(vm, host, proto, "previousNode", tw_previous_node);
    install_method(vm, host, proto, "nextNode", tw_next_node);
    install_method(vm, host, proto, "detach", tw_detach);
    let tw_tag = str_value(vm, "TreeWalker");
    install_symbol_data(vm, host, proto, "toStringTag", tw_tag);

    let iter_proto = make_proto(vm, None);
    install_ctor(vm, host, "NodeIterator", iter_proto, illegal_constructor);
    install_accessor(vm, host, iter_proto, "root", Some(ni_root_getter), None);
    install_accessor(
        vm,
        host,
        iter_proto,
        "referenceNode",
        Some(ni_reference_node_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        iter_proto,
        "pointerBeforeReferenceNode",
        Some(ni_pointer_before_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        iter_proto,
        "whatToShow",
        Some(ni_what_getter),
        None,
    );
    install_accessor(vm, host, iter_proto, "filter", Some(ni_filter_getter), None);
    install_method(vm, host, iter_proto, "nextNode", ni_next_node);
    install_method(vm, host, iter_proto, "previousNode", ni_previous_node);
    install_method(vm, host, iter_proto, "detach", ni_detach);
    let ni_tag = str_value(vm, "NodeIterator");
    install_symbol_data(vm, host, iter_proto, "toStringTag", ni_tag);
    let _ = registry_set(
        vm,
        host,
        "nodeIteratorProto",
        Value::from_object(iter_proto),
    );

    let filter = new_object_with_proto(vm, None);
    for (name, value) in [
        ("SHOW_ALL", 0xFFFF_FFFFu32),
        ("SHOW_ELEMENT", 1),
        ("SHOW_ATTRIBUTE", 2),
        ("SHOW_TEXT", 4),
        ("SHOW_CDATA_SECTION", 8),
        ("SHOW_ENTITY_REFERENCE", 0x10),
        ("SHOW_ENTITY", 0x20),
        ("SHOW_PROCESSING_INSTRUCTION", 0x40),
        ("SHOW_COMMENT", 0x80),
        ("SHOW_DOCUMENT", 0x100),
        ("SHOW_DOCUMENT_TYPE", 0x200),
        ("SHOW_DOCUMENT_FRAGMENT", 0x400),
        ("SHOW_NOTATION", 0x800),
        ("FILTER_ACCEPT", 1),
        ("FILTER_REJECT", 2),
        ("FILTER_SKIP", 3),
    ] {
        install_data(
            vm,
            host,
            filter,
            name,
            Value::from_number(f64::from(value)),
            false,
            true,
            false,
        );
    }
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "NodeFilter",
        Value::from_object(filter),
        true,
        false,
        true,
    );
}

// DOMParser and XMLSerializer

fn dom_parser_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_object(new_object_proto(vm, host, "DOMParser")?))
}

fn dom_parser_parse_from_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let html = arg_string(vm, host, args, 0)?;
    let mime = arg_string(vm, host, args, 1)?.to_ascii_lowercase();
    let doc_node = with_state_mut(|s| {
        let doc = &mut s.page.doc;
        let frag = doc.parse_fragment(&html, LocalName::from("body"), NamespaceId::Html, false);
        let doc_node = doc.create_node(NodeKind::Document);
        if mime.contains("html") {
            let html_el = doc.create_element(LocalName::from("html"), NamespaceId::Html, None);
            let head_el = doc.create_element(LocalName::from("head"), NamespaceId::Html, None);
            let body_el = doc.create_element(LocalName::from("body"), NamespaceId::Html, None);
            doc.append_child(doc_node, html_el);
            doc.append_child(html_el, head_el);
            doc.append_child(html_el, body_el);
            let kids = doc.children(frag);
            for k in kids {
                doc.detach_node(k);
                doc.append_child(body_el, k);
            }
        } else {
            let kids = doc.children(frag);
            for k in kids {
                doc.detach_node(k);
                doc.append_child(doc_node, k);
            }
        }
        doc_node
    });
    Ok(wrap_node_value(vm, doc_node))
}

fn install_dom_parser(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "DOMParser", proto, dom_parser_ctor);
    install_method(
        vm,
        host,
        proto,
        "parseFromString",
        dom_parser_parse_from_string,
    );
}

fn xml_serializer_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_object(new_object_proto(
        vm,
        host,
        "XMLSerializer",
    )?))
}

fn xml_serializer_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, arg(args, 0))?;
    let html = with_state(|s| s.page.outer_html(node));
    let _ = host;
    Ok(str_value(vm, &html))
}

fn install_xml_serializer(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "XMLSerializer", proto, xml_serializer_ctor);
    install_method(
        vm,
        host,
        proto,
        "serializeToString",
        xml_serializer_to_string,
    );
}

// ---------------------------------------------------------------------------
// DOMException, AbortController, AbortSignal
// ---------------------------------------------------------------------------

fn dom_exception_code(name: &str) -> i32 {
    match name {
        "IndexSizeError" => 1,
        "HierarchyRequestError" => 3,
        "WrongDocumentError" => 4,
        "InvalidCharacterError" => 5,
        "NoModificationAllowedError" => 7,
        "NotFoundError" => 8,
        "NotSupportedError" => 9,
        "InUseAttributeError" => 10,
        "InvalidStateError" => 11,
        "SyntaxError" => 12,
        "InvalidModificationError" => 13,
        "NamespaceError" => 14,
        "InvalidAccessError" => 15,
        "TypeMismatchError" => 17,
        "SecurityError" => 18,
        "NetworkError" => 19,
        "AbortError" => 20,
        "URLMismatchError" => 21,
        "QuotaExceededError" => 22,
        "TimeoutError" => 23,
        "InvalidNodeTypeError" => 24,
        "DataCloneError" => 25,
        _ => 0,
    }
}

fn make_dom_exception(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    message: &str,
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "DOMException")?.or(vm.intrinsics.error_proto);
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "message", message);
    define_str_prop(vm, host, obj, "name", name);
    define_prop(
        vm,
        host,
        obj,
        "code",
        Value::from_i32(dom_exception_code(name)),
    );
    Ok(Value::from_object(obj))
}

fn throw_dom_exception(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    message: &str,
) -> JsError {
    let value = make_dom_exception(vm, host, name, message).unwrap_or(Value::NULL);
    let error = JsError::new(ErrorKind::Error, format!("{name}: {message}"));
    vm.record_thrown_value(error.clone(), value);
    error
}

fn dom_exception_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let message = if arg(args, 0).is_undefined() {
        String::new()
    } else {
        arg_string(vm, host, args, 0)?
    };
    let name = if arg(args, 1).is_undefined() {
        "Error".to_owned()
    } else {
        arg_string(vm, host, args, 1)?
    };
    make_dom_exception(vm, host, &name, &message)
}

fn install_dom_exception(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = {
        let __p = vm.intrinsics.error_proto;
        make_proto(vm, __p)
    };
    with_state_mut(|s| s.protos.dom_exception = Some(proto));
    let ctor = install_ctor(vm, host, "DOMException", proto, dom_exception_ctor);
    for (name, code) in [
        ("INDEX_SIZE_ERR", 1),
        ("DOMSTRING_SIZE_ERR", 2),
        ("HIERARCHY_REQUEST_ERR", 3),
        ("WRONG_DOCUMENT_ERR", 4),
        ("INVALID_CHARACTER_ERR", 5),
        ("NO_DATA_ALLOWED_ERR", 6),
        ("NO_MODIFICATION_ALLOWED_ERR", 7),
        ("NOT_FOUND_ERR", 8),
        ("NOT_SUPPORTED_ERR", 9),
        ("INUSE_ATTRIBUTE_ERR", 10),
        ("INVALID_STATE_ERR", 11),
        ("SYNTAX_ERR", 12),
        ("INVALID_MODIFICATION_ERR", 13),
        ("NAMESPACE_ERR", 14),
        ("INVALID_ACCESS_ERR", 15),
        ("VALIDATION_ERR", 16),
        ("TYPE_MISMATCH_ERR", 17),
        ("SECURITY_ERR", 18),
        ("NETWORK_ERR", 19),
        ("ABORT_ERR", 20),
        ("URL_MISMATCH_ERR", 21),
        ("QUOTA_EXCEEDED_ERR", 22),
        ("TIMEOUT_ERR", 23),
        ("INVALID_NODE_TYPE_ERR", 24),
        ("DATA_CLONE_ERR", 25),
    ] {
        install_data(
            vm,
            host,
            ctor,
            name,
            Value::from_i32(code),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            proto,
            name,
            Value::from_i32(code),
            false,
            true,
            false,
        );
    }
}

fn new_abort_signal(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "AbortSignal")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "aborted", Value::FALSE);
    define_prop(vm, host, obj, "reason", Value::UNDEFINED);
    define_prop(vm, host, obj, "onabort", Value::NULL);
    Ok(obj)
}

fn abort_signal_static_abort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let signal = new_abort_signal(vm, host)?;
    let reason = if arg(args, 0).is_undefined() {
        make_dom_exception(vm, host, "AbortError", "The operation was aborted.")?
    } else {
        arg(args, 0)
    };
    let _ = set_prop_named(vm, host, Value::from_object(signal), "aborted", Value::TRUE);
    let _ = set_prop_named(vm, host, Value::from_object(signal), "reason", reason);
    Ok(Value::from_object(signal))
}

fn abort_signal_static_timeout(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let signal = new_abort_signal(vm, host)?;
    Ok(Value::from_object(signal))
}

fn abort_signal_static_any(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let signal = new_abort_signal(vm, host)?;
    let signals = arg(args, 0);
    if signals.is_object() {
        let len = array_len(vm, host, signals);
        for i in 0..len {
            let item = get_element(vm, host, signals, Value::from_i32(i as i32))?;
            if get_prop_bool(vm, host, item, "aborted") {
                let reason = get_prop_named(vm, host, item, "reason").unwrap_or(Value::UNDEFINED);
                let _ =
                    set_prop_named(vm, host, Value::from_object(signal), "aborted", Value::TRUE);
                let _ = set_prop_named(vm, host, Value::from_object(signal), "reason", reason);
                break;
            }
        }
    }
    Ok(Value::from_object(signal))
}

fn abort_signal_throw_if_aborted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if get_prop_bool(vm, host, this, "aborted") {
        let reason = get_prop_named(vm, host, this, "reason")?;
        let text = value_to_string(vm, host, reason).unwrap_or_else(|_| "AbortError".to_owned());
        return Err(JsError::new(ErrorKind::Error, text));
    }
    Ok(Value::UNDEFINED)
}

fn abort_controller_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "AbortController")?;
    let obj = new_object_with_proto(vm, proto);
    let signal = new_abort_signal(vm, host)?;
    define_prop(vm, host, obj, "signal", Value::from_object(signal));
    Ok(Value::from_object(obj))
}

fn abort_controller_abort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let signal = get_prop_named(vm, host, this, "signal")?;
    let Some(signal_id) = signal.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    if {
        let __v = get_prop_named(vm, host, signal, "aborted")?;
        to_bool(vm, __v)
    } {
        return Ok(Value::UNDEFINED);
    }
    let reason = if arg(args, 0).is_undefined() {
        make_dom_exception(vm, host, "AbortError", "The operation was aborted.")?
    } else {
        arg(args, 0)
    };
    let _ = set_prop_named(vm, host, signal, "aborted", Value::TRUE);
    let _ = set_prop_named(vm, host, signal, "reason", reason);
    let event = create_event_obj(vm, host, "Event", "abort", false, false);
    let _ = dispatch_object_event(vm, host, signal_id, event);
    let _ = obj;
    Ok(Value::UNDEFINED)
}

fn install_abort(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let signal_proto = make_proto(vm, parent);
    with_state_mut(|s| s.protos.abort_signal = Some(signal_proto));
    let signal_ctor = install_ctor(vm, host, "AbortSignal", signal_proto, illegal_constructor);
    install_method(
        vm,
        host,
        signal_proto,
        "throwIfAborted",
        abort_signal_throw_if_aborted,
    );
    install_method(vm, host, signal_ctor, "abort", abort_signal_static_abort);
    install_method(
        vm,
        host,
        signal_ctor,
        "timeout",
        abort_signal_static_timeout,
    );
    install_method(vm, host, signal_ctor, "any", abort_signal_static_any);
    let signal_tag = str_value(vm, "AbortSignal");
    install_symbol_data(vm, host, signal_proto, "toStringTag", signal_tag);

    let controller_proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.abort_controller = Some(controller_proto));
    install_ctor(
        vm,
        host,
        "AbortController",
        controller_proto,
        abort_controller_ctor,
    );
    install_method(vm, host, controller_proto, "abort", abort_controller_abort);
    let controller_tag = str_value(vm, "AbortController");
    install_symbol_data(vm, host, controller_proto, "toStringTag", controller_tag);
}

// ---------------------------------------------------------------------------
// MessageChannel, MessagePort, BroadcastChannel
// ---------------------------------------------------------------------------

fn message_port_deliver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target_val = arg(args, 0);
    let data = arg(args, 1);
    let Some(target_id) = target_val.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    if {
        let __v = get_hidden(vm, host, target_id, "__ks_closed")?;
        to_bool(vm, __v)
    } {
        return Ok(Value::UNDEFINED);
    }
    let event = create_event_obj(vm, host, "MessageEvent", "message", false, false);
    let _ = set_prop_named(vm, host, event, "data", data);
    let origin_text = with_state(|s| s.url.origin().ascii_serialization());
    let origin_val = str_value(vm, &origin_text);
    let _ = set_prop_named(vm, host, event, "origin", origin_val);
    let _ = dispatch_object_event(vm, host, target_id, event);
    Ok(Value::UNDEFINED)
}

fn window_deliver_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = arg(args, 0);
    let origin_text = arg_string(vm, host, args, 1).unwrap_or_default();
    let event = create_event_obj(vm, host, "MessageEvent", "message", false, false);
    let _ = set_prop_named(vm, host, event, "data", data);
    let origin_val = str_value(vm, &origin_text);
    let _ = set_prop_named(vm, host, event, "origin", origin_val);
    let _ = dispatch_window_event_value(vm, host, event);
    Ok(Value::UNDEFINED)
}

fn new_message_port(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "MessagePort")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "onmessage", Value::NULL);
    define_prop(vm, host, obj, "onmessageerror", Value::NULL);
    define_hidden(vm, host, obj, "__ks_peer", Value::NULL);
    define_hidden(vm, host, obj, "__ks_closed", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_started", Value::FALSE);
    Ok(obj)
}

fn message_port_post_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    if {
        let __v = get_hidden(vm, host, obj, "__ks_closed")?;
        to_bool(vm, __v)
    } {
        return Ok(Value::UNDEFINED);
    }
    let peer = get_hidden(vm, host, obj, "__ks_peer")?;
    if !peer.is_object() {
        return Ok(Value::UNDEFINED);
    }
    let data = arg(args, 0);
    let deliver = registry_get(vm, host, "portDeliver")?;
    let _ = timer_schedule(vm, 0.0, None, deliver, vec![peer, data], false);
    Ok(Value::UNDEFINED)
}

fn message_port_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_started", Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

fn message_port_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_closed", Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

fn message_channel_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "MessageChannel")?;
    let obj = new_object_with_proto(vm, proto);
    let port1 = new_message_port(vm, host)?;
    let port2 = new_message_port(vm, host)?;
    set_hidden(vm, host, port1, "__ks_peer", Value::from_object(port2))?;
    set_hidden(vm, host, port2, "__ks_peer", Value::from_object(port1))?;
    define_prop(vm, host, obj, "port1", Value::from_object(port1));
    define_prop(vm, host, obj, "port2", Value::from_object(port2));
    Ok(Value::from_object(obj))
}

fn install_message_channel(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let port_proto = make_proto(vm, parent);
    with_state_mut(|s| s.protos.message_port = Some(port_proto));
    install_ctor(vm, host, "MessagePort", port_proto, illegal_constructor);
    install_method(
        vm,
        host,
        port_proto,
        "postMessage",
        message_port_post_message,
    );
    install_method(vm, host, port_proto, "start", message_port_start);
    install_method(vm, host, port_proto, "close", message_port_close);

    let channel_proto = make_proto(vm, None);
    install_ctor(
        vm,
        host,
        "MessageChannel",
        channel_proto,
        message_channel_ctor,
    );

    let deliver = {
        let __a = vm.intern("__ks_portDeliver");
        vm.register_native(__a, message_port_deliver)
    };
    let _ = registry_set(vm, host, "portDeliver", deliver);
    let window_deliver = {
        let __a = vm.intern("__ks_windowDeliver");
        vm.register_native(__a, window_deliver_message)
    };
    let _ = registry_set(vm, host, "windowDeliver", window_deliver);
}

fn bc_channels(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    create: bool,
) -> Result<Option<Value>, JsError> {
    let global = global_object_id(vm);
    let existing = get_hidden(vm, host, global, "__ks_bc_channels")?;
    if existing.is_object() {
        return Ok(Some(existing));
    }
    if !create {
        return Ok(None);
    }
    let array = make_js_array(vm, host, &[], None);
    install_data(
        vm,
        host,
        global,
        "__ks_bc_channels",
        array,
        true,
        false,
        true,
    );
    Ok(Some(array))
}

fn broadcast_channel_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let proto = proto_of_global(vm, host, "BroadcastChannel")?;
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "name", &name);
    define_prop(vm, host, obj, "onmessage", Value::NULL);
    define_prop(vm, host, obj, "onmessageerror", Value::NULL);
    define_hidden(vm, host, obj, "__ks_closed", Value::FALSE);
    if let Some(array) = bc_channels(vm, host, true)? {
        let len = array_len(vm, host, array);
        set_element(
            vm,
            host,
            array,
            Value::from_i32(len as i32),
            Value::from_object(obj),
            false,
        )?;
    }
    Ok(Value::from_object(obj))
}

fn broadcast_channel_post_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    if {
        let __v = get_hidden(vm, host, obj, "__ks_closed")?;
        to_bool(vm, __v)
    } {
        return Ok(Value::UNDEFINED);
    }
    let name = get_prop_named(vm, host, this, "name")
        .map(|v| value_to_string(vm, host, v).unwrap_or_default())
        .unwrap_or_default();
    let data = arg(args, 0);
    let Some(array) = bc_channels(vm, host, false)? else {
        return Ok(Value::UNDEFINED);
    };
    let len = array_len(vm, host, array);
    let deliver = registry_get(vm, host, "portDeliver")?;
    for i in 0..len {
        let target = get_element(vm, host, array, Value::from_i32(i as i32))?;
        let Some(target_id) = target.as_object() else {
            continue;
        };
        if target_id == obj {
            continue;
        }
        if {
            let __v = get_hidden(vm, host, target_id, "__ks_closed")?;
            to_bool(vm, __v)
        } {
            continue;
        }
        let target_name = get_prop_named(vm, host, target, "name")
            .map(|v| value_to_string(vm, host, v).unwrap_or_default())
            .unwrap_or_default();
        if target_name != name {
            continue;
        }
        let _ = timer_schedule(vm, 0.0, None, deliver, vec![target, data], false);
    }
    Ok(Value::UNDEFINED)
}

fn broadcast_channel_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_closed", Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

fn install_broadcast_channel(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    install_ctor(vm, host, "BroadcastChannel", proto, broadcast_channel_ctor);
    install_method(
        vm,
        host,
        proto,
        "postMessage",
        broadcast_channel_post_message,
    );
    install_method(vm, host, proto, "close", broadcast_channel_close);
}

// ---------------------------------------------------------------------------
// performance, crypto, console, customElements
// ---------------------------------------------------------------------------

fn performance_now(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let now = with_state(|s| s.timers.now_ms);
    Ok(Value::from_number(now))
}

fn perf_entries_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let existing = get_hidden(vm, host, obj, "__ks_entries")?;
    if existing.is_object() {
        return Ok(existing);
    }
    let array = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_entries", array)?;
    Ok(array)
}

fn make_perf_entry(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    entry_type: &str,
    start_time: f64,
    duration: f64,
) -> Value {
    let obj = new_object_with_proto(vm, None);
    define_str_prop(vm, host, obj, "name", name);
    define_str_prop(vm, host, obj, "entryType", entry_type);
    define_prop(vm, host, obj, "startTime", Value::from_number(start_time));
    define_prop(vm, host, obj, "duration", Value::from_number(duration));
    Value::from_object(obj)
}

fn performance_mark(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let now = with_state(|s| s.timers.now_ms);
    let entry = make_perf_entry(vm, host, &name, "mark", now, 0.0);
    let entries = perf_entries_array(vm, host, this)?;
    let len = array_len(vm, host, entries);
    set_element(vm, host, entries, Value::from_i32(len as i32), entry, false)?;
    Ok(Value::UNDEFINED)
}

fn find_mark_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: Value,
    name: &str,
) -> Option<f64> {
    let len = array_len(vm, host, entries);
    for i in 0..len {
        let entry = get_element(vm, host, entries, Value::from_i32(i as i32)).ok()?;
        let entry_name = get_prop_named(vm, host, entry, "name").ok()?;
        if value_to_string(vm, host, entry_name).ok().as_deref() == Some(name) {
            let start = get_prop_named(vm, host, entry, "startTime").ok()?;
            return value_to_number(vm, host, start).ok();
        }
    }
    None
}

fn performance_measure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let entries = perf_entries_array(vm, host, this)?;
    let now = with_state(|s| s.timers.now_ms);
    let start_arg = arg(args, 1);
    let end_arg = arg(args, 2);
    let start = if start_arg.is_string() {
        let text = value_to_string(vm, host, start_arg)?;
        find_mark_time(vm, host, entries, &text).unwrap_or(0.0)
    } else if start_arg.is_undefined() {
        0.0
    } else {
        value_to_number(vm, host, start_arg).unwrap_or(0.0)
    };
    let end = if end_arg.is_string() {
        let text = value_to_string(vm, host, end_arg)?;
        find_mark_time(vm, host, entries, &text).unwrap_or(now)
    } else if end_arg.is_undefined() {
        now
    } else {
        value_to_number(vm, host, end_arg).unwrap_or(now)
    };
    let duration = (end - start).max(0.0);
    let entry = make_perf_entry(vm, host, &name, "measure", start, duration);
    let len = array_len(vm, host, entries);
    set_element(vm, host, entries, Value::from_i32(len as i32), entry, false)?;
    Ok(Value::UNDEFINED)
}

fn performance_get_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    perf_entries_array(vm, host, this)
}

fn filter_perf_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    name_filter: Option<String>,
    type_filter: Option<String>,
) -> Result<Value, JsError> {
    let entries = perf_entries_array(vm, host, this)?;
    let len = array_len(vm, host, entries);
    let mut out = Vec::new();
    for i in 0..len {
        let entry = get_element(vm, host, entries, Value::from_i32(i as i32))?;
        if let Some(ref want_name) = name_filter {
            let entry_name = get_prop_str(vm, host, entry, "name");
            if entry_name != *want_name {
                continue;
            }
        }
        if let Some(ref want_type) = type_filter {
            let entry_type = get_prop_str(vm, host, entry, "entryType");
            if entry_type != *want_type {
                continue;
            }
        }
        out.push(entry);
    }
    Ok(make_js_array(vm, host, &out, None))
}

fn performance_get_entries_by_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let entry_type = opt_string(vm, host, args, 1)?;
    filter_perf_entries(vm, host, this, Some(name), entry_type)
}

fn performance_get_entries_by_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let entry_type = arg_string(vm, host, args, 0)?;
    filter_perf_entries(vm, host, this, None, Some(entry_type))
}

fn performance_clear_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    entry_type: &str,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name_filter = opt_string(vm, host, args, 0)?;
    let entries = perf_entries_array(vm, host, this)?;
    let len = array_len(vm, host, entries);
    let mut kept = Vec::new();
    for i in 0..len {
        let entry = get_element(vm, host, entries, Value::from_i32(i as i32))?;
        let kind = get_prop_str(vm, host, entry, "entryType");
        let name = get_prop_str(vm, host, entry, "name");
        let remove = kind == entry_type && name_filter.as_ref().map_or(true, |want| name == *want);
        if !remove {
            kept.push(entry);
        }
    }
    let array = make_js_array(vm, host, &kept, None);
    set_hidden(vm, host, obj, "__ks_entries", array)?;
    Ok(Value::UNDEFINED)
}

fn performance_clear_marks(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    performance_clear_entries(vm, host, this, args, "mark")
}

fn performance_clear_measures(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    performance_clear_entries(vm, host, this, args, "measure")
}

fn performance_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn performance_to_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    perf_entries_array(vm, host, this)
}

fn install_performance(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "Performance", proto, illegal_constructor);
    install_method(vm, host, proto, "now", performance_now);
    install_method(vm, host, proto, "mark", performance_mark);
    install_method(vm, host, proto, "measure", performance_measure);
    install_method(vm, host, proto, "getEntries", performance_get_entries);
    install_method(
        vm,
        host,
        proto,
        "getEntriesByName",
        performance_get_entries_by_name,
    );
    install_method(
        vm,
        host,
        proto,
        "getEntriesByType",
        performance_get_entries_by_type,
    );
    install_method(vm, host, proto, "clearMarks", performance_clear_marks);
    install_method(vm, host, proto, "clearMeasures", performance_clear_measures);
    install_method(vm, host, proto, "clearResourceTimings", performance_noop);
    install_method(
        vm,
        host,
        proto,
        "setResourceTimingBufferSize",
        performance_noop,
    );
    install_method(vm, host, proto, "toJSON", performance_to_json);
    let perf = new_object_with_proto(vm, Some(proto));
    define_prop(vm, host, perf, "timeOrigin", Value::from_f64(0.0));
    let entries = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, perf, "__ks_entries", entries);
    let timing = new_object_with_proto(vm, None);
    for name in [
        "navigationStart",
        "unloadEventStart",
        "unloadEventEnd",
        "redirectStart",
        "redirectEnd",
        "fetchStart",
        "domainLookupStart",
        "domainLookupEnd",
        "connectStart",
        "connectEnd",
        "requestStart",
        "responseStart",
        "responseEnd",
        "domLoading",
        "domInteractive",
        "domContentLoadedEventStart",
        "domContentLoadedEventEnd",
        "domComplete",
        "loadEventStart",
        "loadEventEnd",
    ] {
        define_prop(vm, host, timing, name, Value::from_i32(0));
    }
    define_prop(vm, host, perf, "timing", Value::from_object(timing));
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "performance",
        Value::from_object(perf),
        true,
        true,
        true,
    );
}

fn crypto_get_random_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    if !target.is_object() {
        return Err(type_error("getRandomValues requires a typed array"));
    }
    let len = array_len(vm, host, target);
    if len > 65536 {
        return Err(JsError::new(ErrorKind::RangeError, "QuotaExceededError"));
    }
    for i in 0..len {
        let r = with_state_mut(|s| s.next_random_u64());
        let value = (r & 0xFFFF_FFFF) as f64;
        set_element(
            vm,
            host,
            target,
            Value::from_i32(i as i32),
            Value::from_number(value),
            false,
        )?;
    }
    Ok(target)
}

fn crypto_random_uuid(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let a = with_state_mut(|s| s.next_random_u64());
    let b = with_state_mut(|s| s.next_random_u64());
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&a.to_be_bytes());
    bytes[8..].copy_from_slice(&b.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    let text = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    );
    Ok(str_value(vm, &text))
}

fn install_crypto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "Crypto", proto, illegal_constructor);
    install_method(vm, host, proto, "getRandomValues", crypto_get_random_values);
    install_method(vm, host, proto, "randomUUID", crypto_random_uuid);
    let crypto = new_object_with_proto(vm, Some(proto));
    let subtle = new_object_with_proto(vm, None);
    define_prop(vm, host, crypto, "subtle", Value::from_object(subtle));
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "crypto",
        Value::from_object(crypto),
        true,
        true,
        true,
    );
}

// console

fn format_console_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> String {
    if value.is_string() || value.is_number() || value.is_bool() || value.is_nullish() {
        return with_js_str(vm, value, |s| s.to_owned());
    }
    if value.is_object() {
        if let Some(text) = json_stringify(vm, host, value) {
            return text;
        }
    }
    value_to_string(vm, host, value).unwrap_or_default()
}

fn format_console_args(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> String {
    let mut out = String::new();
    for (i, &value) in args.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&format_console_value(vm, host, value));
    }
    out
}

fn console_record(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let line = format_console_args(vm, host, args);
    with_state_mut(|s| s.console_logs.push(line));
    Ok(Value::UNDEFINED)
}

fn console_group_end(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn console_assert(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let condition = to_bool(vm, arg(args, 0));
    if !condition {
        let rest = args.get(1..).unwrap_or(&[]);
        let detail = format_console_args(vm, host, rest);
        let line = if detail.is_empty() {
            "Assertion failed".to_owned()
        } else {
            format!("Assertion failed: {detail}")
        };
        with_state_mut(|s| s.console_logs.push(line));
    }
    Ok(Value::UNDEFINED)
}

fn console_count(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let label = opt_string(vm, host, args, 0)?.unwrap_or_else(|| "default".to_owned());
    let counts = get_hidden(vm, host, obj, "__ks_counts")?;
    let counts_obj = if let Some(id) = counts.as_object() {
        id
    } else {
        let id = new_object_with_proto(vm, None);
        set_hidden(vm, host, obj, "__ks_counts", Value::from_object(id))?;
        id
    };
    let atom = vm.intern(&label);
    let prev = get_property(vm, host, Value::from_object(counts_obj), atom)?
        .as_i32()
        .unwrap_or(0);
    let next = prev + 1;
    set_property(
        vm,
        host,
        Value::from_object(counts_obj),
        atom,
        Value::from_i32(next),
        false,
    )?;
    with_state_mut(|s| s.console_logs.push(format!("{label}: {next}")));
    Ok(Value::UNDEFINED)
}

fn console_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let label = opt_string(vm, host, args, 0)?.unwrap_or_else(|| "default".to_owned());
    let timers = get_hidden(vm, host, obj, "__ks_timers")?;
    let timers_obj = if let Some(id) = timers.as_object() {
        id
    } else {
        let id = new_object_with_proto(vm, None);
        set_hidden(vm, host, obj, "__ks_timers", Value::from_object(id))?;
        id
    };
    let now = with_state(|s| s.timers.now_ms);
    let atom = vm.intern(&label);
    set_property(
        vm,
        host,
        Value::from_object(timers_obj),
        atom,
        Value::from_number(now),
        false,
    )?;
    Ok(Value::UNDEFINED)
}

fn console_time_end(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let label = opt_string(vm, host, args, 0)?.unwrap_or_else(|| "default".to_owned());
    let timers = get_hidden(vm, host, obj, "__ks_timers")?;
    let start = if let Some(id) = timers.as_object() {
        let atom = vm.intern(&label);
        let __v = get_property(vm, host, Value::from_object(id), atom)?;
        value_to_number(vm, host, __v).unwrap_or(0.0)
    } else {
        0.0
    };
    let now = with_state(|s| s.timers.now_ms);
    let elapsed = (now - start).max(0.0);
    with_state_mut(|s| s.console_logs.push(format!("{label}: {elapsed:.3}ms")));
    Ok(Value::UNDEFINED)
}

fn console_clear(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    with_state_mut(|s| s.console_logs.clear());
    Ok(Value::UNDEFINED)
}

fn install_console_override(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let console = new_object_with_proto(vm, None);
    for name in [
        "log",
        "info",
        "debug",
        "warn",
        "error",
        "trace",
        "group",
        "groupCollapsed",
        "table",
        "dir",
        "dirxml",
    ] {
        install_method(vm, host, console, name, console_record);
    }
    install_method(vm, host, console, "groupEnd", console_group_end);
    install_method(vm, host, console, "assert", console_assert);
    install_method(vm, host, console, "count", console_count);
    install_method(vm, host, console, "time", console_time);
    install_method(vm, host, console, "timeEnd", console_time_end);
    install_method(vm, host, console, "clear", console_clear);
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "console",
        Value::from_object(console),
        true,
        false,
        true,
    );
}

// customElements

fn custom_elements_define(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let ctor = arg(args, 1);
    with_state_mut(|s| {
        s.custom_elements.insert(name, ctor);
    });
    Ok(Value::UNDEFINED)
}

fn custom_elements_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let found = with_state(|s| s.custom_elements.get(&name).copied());
    Ok(found.unwrap_or(Value::UNDEFINED))
}

fn custom_elements_get_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ctor = arg(args, 0);
    let found = with_state(|s| {
        s.custom_elements
            .iter()
            .find(|&(_, &v)| v == ctor)
            .map(|(k, _)| k.clone())
    });
    Ok(match found {
        Some(name) => str_value(vm, &name),
        None => Value::NULL,
    })
}

fn custom_elements_when_defined(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let found = with_state(|s| s.custom_elements.get(&name).copied());
    promise_resolve(vm, host, found.unwrap_or(Value::UNDEFINED))
}

fn custom_elements_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn install_custom_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let registry_obj = new_object_with_proto(vm, None);
    install_method(vm, host, registry_obj, "define", custom_elements_define);
    install_method(vm, host, registry_obj, "get", custom_elements_get);
    install_method(vm, host, registry_obj, "getName", custom_elements_get_name);
    install_method(
        vm,
        host,
        registry_obj,
        "whenDefined",
        custom_elements_when_defined,
    );
    install_method(vm, host, registry_obj, "upgrade", custom_elements_noop);
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "customElements",
        Value::from_object(registry_obj),
        true,
        true,
        true,
    );
}

// ---------------------------------------------------------------------------
// Base64, TextEncoder, TextDecoder, structuredClone
// ---------------------------------------------------------------------------

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn base64_decode_char(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(cleaned.len() / 4 * 3);
    for chunk in cleaned.chunks(4) {
        let c0 = base64_decode_char(chunk[0])?;
        let c1 = base64_decode_char(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        let c2 = if pad2 {
            0
        } else {
            base64_decode_char(chunk[2])?
        };
        let c3 = if pad3 {
            0
        } else {
            base64_decode_char(chunk[3])?
        };
        let n = ((c0 as u32) << 18) | ((c1 as u32) << 12) | ((c2 as u32) << 6) | (c3 as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        if !pad2 {
            out.push(((n >> 8) & 0xFF) as u8);
        }
        if !pad3 {
            out.push((n & 0xFF) as u8);
        }
    }
    Some(out)
}

fn btoa_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string(vm, host, args, 0)?;
    let mut bytes = Vec::with_capacity(input.len());
    for c in input.chars() {
        let code = c as u32;
        if code > 255 {
            return Err(JsError::new(ErrorKind::Error, "InvalidCharacterError"));
        }
        bytes.push(code as u8);
    }
    let encoded = base64_encode(&bytes);
    Ok(str_value(vm, &encoded))
}

fn atob_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string(vm, host, args, 0)?;
    let bytes = base64_decode(&input)
        .ok_or_else(|| JsError::new(ErrorKind::Error, "InvalidCharacterError"))?;
    let text: String = bytes.into_iter().map(|b| b as char).collect();
    Ok(str_value(vm, &text))
}

fn make_uint8_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    bytes: &[u8],
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "Uint8Array");
    if !ctor.is_object() {
        return Ok(Value::UNDEFINED);
    }
    let array =
        vm.construct_value_with_target(host, ctor, &[Value::from_u32(bytes.len() as u32)], ctor)?;
    for (i, &byte) in bytes.iter().enumerate() {
        set_element(
            vm,
            host,
            array,
            Value::from_i32(i as i32),
            Value::from_i32(i32::from(byte)),
            false,
        )?;
    }
    Ok(array)
}

fn read_bytes_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<u8>, JsError> {
    if value.is_nullish() {
        return Ok(Vec::new());
    }
    if let Some(sid) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(sid);
        return Ok(text.into_bytes());
    }
    if !value.is_object() {
        return Ok(Vec::new());
    }
    let length = get_prop_named(vm, host, value, "length").ok();
    if let Some(len_val) = length
        && !len_val.is_undefined()
        && (len_val.is_number() || len_val.is_i32())
    {
        let len = value_to_number(vm, host, len_val).unwrap_or(0.0).max(0.0) as usize;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
            let n = value_to_number(vm, host, item).unwrap_or(0.0) as i32;
            out.push(n as u8);
        }
        return Ok(out);
    }
    let byte_len = get_prop_named(vm, host, value, "byteLength").ok();
    if let Some(bl) = byte_len
        && !bl.is_undefined()
    {
        let ctor = global_value(vm, "Uint8Array");
        if ctor.is_object()
            && let Ok(view) = vm.construct_value_with_target(host, ctor, &[value], ctor)
        {
            return read_bytes_value(vm, host, view);
        }
    }
    Ok(Vec::new())
}

fn text_encoder_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "TextEncoder")?;
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "encoding", "utf-8");
    Ok(Value::from_object(obj))
}

fn text_encoder_encode(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = if arg(args, 0).is_undefined() {
        String::new()
    } else {
        arg_string(vm, host, args, 0)?
    };
    make_uint8_array(vm, host, text.as_bytes())
}

fn text_encoder_encode_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = arg_string(vm, host, args, 0)?;
    let dest = arg(args, 1);
    let bytes = text.as_bytes();
    let cap = array_len(vm, host, dest);
    let written = bytes.len().min(cap);
    for (i, &byte) in bytes.iter().take(written).enumerate() {
        set_element(
            vm,
            host,
            dest,
            Value::from_i32(i as i32),
            Value::from_i32(i32::from(byte)),
            false,
        )?;
    }
    let result = new_object_with_proto(vm, None);
    define_prop(
        vm,
        host,
        result,
        "read",
        Value::from_u32(text.chars().count() as u32),
    );
    define_prop(vm, host, result, "written", Value::from_u32(written as u32));
    Ok(Value::from_object(result))
}

fn text_decoder_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "TextDecoder")?;
    let obj = new_object_with_proto(vm, proto);
    let label = opt_string(vm, host, args, 0)?
        .unwrap_or_else(|| "utf-8".to_owned())
        .to_ascii_lowercase();
    let options = arg(args, 1);
    let fatal = init_bool(vm, host, options, "fatal", false)?;
    let ignore_bom = init_bool(vm, host, options, "ignoreBOM", false)?;
    define_str_prop(vm, host, obj, "encoding", &label);
    define_prop(vm, host, obj, "fatal", bool_val(fatal));
    define_prop(vm, host, obj, "ignoreBOM", bool_val(ignore_bom));
    Ok(Value::from_object(obj))
}

fn text_decoder_decode(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg(args, 0);
    let bytes = if input.is_undefined() {
        Vec::new()
    } else {
        read_bytes_value(vm, host, input)?
    };
    let fatal = get_prop_bool(vm, host, this, "fatal");
    let ignore_bom = get_prop_bool(vm, host, this, "ignoreBOM");
    let mut text = match std::str::from_utf8(&bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => {
            if fatal {
                return Err(type_error("The encoded data was not valid"));
            }
            String::from_utf8_lossy(&bytes).into_owned()
        }
    };
    if !ignore_bom {
        if let Some(rest) = text.strip_prefix('\u{FEFF}') {
            text = rest.to_owned();
        }
    }
    Ok(str_value(vm, &text))
}

fn install_text_codecs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let encoder_proto = make_proto(vm, None);
    install_ctor(vm, host, "TextEncoder", encoder_proto, text_encoder_ctor);
    install_method(vm, host, encoder_proto, "encode", text_encoder_encode);
    install_method(
        vm,
        host,
        encoder_proto,
        "encodeInto",
        text_encoder_encode_into,
    );
    let decoder_proto = make_proto(vm, None);
    install_ctor(vm, host, "TextDecoder", decoder_proto, text_decoder_ctor);
    install_method(vm, host, decoder_proto, "decode", text_decoder_decode);
}

fn structured_clone_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    if !value.is_object() {
        return Ok(value);
    }
    let Some(id) = value.as_object() else {
        return Ok(value);
    };
    if let Some(&existing) = seen.get(&id.raw()) {
        return Ok(existing);
    }
    let kind = vm.heap.kind_of(id);
    if is_callable(vm, value) {
        return Err(JsError::new(
            ErrorKind::Error,
            "DataCloneError: function cannot be cloned",
        ));
    }
    match kind {
        ObjectKind::Array => {
            let len = array_len(vm, host, value);
            let array = make_js_array(vm, host, &[], None);
            seen.insert(id.raw(), array);
            for i in 0..len {
                let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
                let cloned = structured_clone_inner(vm, host, item, seen)?;
                set_element(vm, host, array, Value::from_i32(i as i32), cloned, false)?;
            }
            Ok(array)
        }
        ObjectKind::ArrayBuffer | ObjectKind::TypedArray => {
            let bytes = read_bytes_value(vm, host, value)?;
            let view = make_uint8_array(vm, host, &bytes)?;
            if kind == ObjectKind::ArrayBuffer {
                let buffer = get_prop_named(vm, host, view, "buffer")?;
                seen.insert(id.raw(), buffer);
                Ok(buffer)
            } else {
                let ctor = get_prop_named(vm, host, value, "constructor")?;
                let len = array_len(vm, host, value);
                if ctor.is_object() && is_callable(vm, ctor) {
                    if let Ok(clone) = vm.construct_value_with_target(
                        host,
                        ctor,
                        &[Value::from_u32(len as u32)],
                        ctor,
                    ) {
                        seen.insert(id.raw(), clone);
                        for i in 0..len {
                            let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
                            let _ = set_element(
                                vm,
                                host,
                                clone,
                                Value::from_i32(i as i32),
                                item,
                                false,
                            );
                        }
                        return Ok(clone);
                    }
                }
                seen.insert(id.raw(), view);
                Ok(view)
            }
        }
        ObjectKind::Date => {
            let get_time = get_prop_named(vm, host, value, "getTime")?;
            let time = vm.call_value(get_time, value, &[], host)?;
            let date_ctor = global_value(vm, "Date");
            vm.construct_value_with_target(host, date_ctor, &[time], date_ctor)
        }
        ObjectKind::Host | ObjectKind::DomNode => Ok(value),
        _ => {
            let clone_id = {
                let __p = vm.intrinsics.object_proto;
                new_object_with_proto(vm, __p)
            };
            let clone = Value::from_object(clone_id);
            seen.insert(id.raw(), clone);
            let keys = own_property_keys(vm, host, value)?;
            for key in keys {
                let Some(sid) = key.as_string() else {
                    continue;
                };
                let key_text = vm.heap.strings.to_rust_string_lossy(sid);
                let atom = vm.intern(&key_text);
                let item = get_property(vm, host, value, atom)?;
                let cloned = structured_clone_inner(vm, host, item, seen)?;
                let _ = set_property(vm, host, clone, atom, cloned, false);
            }
            Ok(clone)
        }
    }
}

fn structured_clone_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut seen = FxHashMap::default();
    structured_clone_inner(vm, host, arg(args, 0), &mut seen)
}

// ---------------------------------------------------------------------------
// Network: Headers, Request, Response, fetch, XMLHttpRequest, FormData, Blob, File, FileReader
// ---------------------------------------------------------------------------

fn get_hidden_string_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
) -> Result<Vec<String>, JsError> {
    let array = get_hidden(vm, host, obj, key)?;
    if !array.is_object() {
        return Ok(Vec::new());
    }
    let len = array_len(vm, host, array);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let item = get_element(vm, host, array, Value::from_i32(i as i32))?;
        out.push(value_to_string(vm, host, item)?);
    }
    Ok(out)
}

fn set_hidden_string_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
    items: &[String],
) -> Result<(), JsError> {
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        values.push(str_value(vm, item));
    }
    let array = make_js_array(vm, host, &values, None);
    set_hidden(vm, host, obj, key, array)
}

fn bytes_to_js_array(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, bytes: &[u8]) -> Value {
    let mut values = Vec::with_capacity(bytes.len());
    for &byte in bytes {
        values.push(Value::from_i32(i32::from(byte)));
    }
    make_js_array(vm, host, &values, None)
}

fn js_array_to_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<u8>, JsError> {
    if !value.is_object() {
        return Ok(Vec::new());
    }
    let len = array_len(vm, host, value);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
        let n = value_to_number(vm, host, item).unwrap_or(0.0) as i32;
        out.push(n as u8);
    }
    Ok(out)
}

fn body_to_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<u8>, JsError> {
    if value.is_nullish() {
        return Ok(Vec::new());
    }
    if let Some(sid) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(sid);
        return Ok(text.into_bytes());
    }
    if let Some(id) = value.as_object() {
        if let Ok(bytes) = get_hidden(vm, host, id, "__ks_blob_bytes")
            && bytes.is_object()
        {
            return js_array_to_bytes(vm, host, bytes);
        }
        if let Ok(params) = get_hidden_string(vm, host, id, "__ks_params")
            && let Some(text) = params
        {
            return Ok(text.into_bytes());
        }
    }
    if value.is_object() {
        let kind = vm.heap.kind_of(value.as_object().unwrap());
        if matches!(kind, ObjectKind::ArrayBuffer | ObjectKind::TypedArray) {
            return read_bytes_value(vm, host, value);
        }
    }
    let text = value_to_string(vm, host, value)?;
    Ok(text.into_bytes())
}

fn headers_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<(String, String)>, JsError> {
    let flat = get_hidden_string_array(vm, host, obj, "__ks_entries")?;
    let mut pairs = Vec::with_capacity(flat.len() / 2);
    let mut i = 0;
    while i + 1 < flat.len() {
        pairs.push((flat[i].clone(), flat[i + 1].clone()));
        i += 2;
    }
    Ok(pairs)
}

fn headers_store(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    pairs: &[(String, String)],
) -> Result<(), JsError> {
    let mut flat = Vec::with_capacity(pairs.len() * 2);
    for (k, v) in pairs {
        flat.push(k.clone());
        flat.push(v.clone());
    }
    set_hidden_string_array(vm, host, obj, "__ks_entries", &flat)
}

fn new_headers_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    pairs: &[(String, String)],
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "Headers")?;
    let obj = new_object_with_proto(vm, proto);
    headers_store(vm, host, obj, pairs)?;
    Ok(obj)
}

fn headers_from_init(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
) -> Result<ObjectId, JsError> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    if init.is_object() {
        if let Some(id) = init.as_object()
            && let Ok(existing) = get_hidden_string_array(vm, host, id, "__ks_entries")
            && !existing.is_empty()
        {
            let mut i = 0;
            while i + 1 < existing.len() {
                pairs.push((existing[i].clone(), existing[i + 1].clone()));
                i += 2;
            }
            return new_headers_object(vm, host, &pairs);
        }
        if is_array_value(vm, host, init) {
            let len = array_len(vm, host, init);
            for i in 0..len {
                let pair = get_element(vm, host, init, Value::from_i32(i as i32))?;
                let key_val = get_element(vm, host, pair, Value::from_i32(0))?;
                let value_val = get_element(vm, host, pair, Value::from_i32(1))?;
                let key = value_to_string(vm, host, key_val)?
                    .trim()
                    .to_ascii_lowercase();
                let value = value_to_string(vm, host, value_val)?;
                pairs.push((key, value));
            }
        } else if init.is_string() {
            let text = value_to_string(vm, host, init)?;
            for line in text.split(|c| c == '\r' || c == '\n') {
                if line.is_empty() {
                    continue;
                }
                if let Some((k, v)) = line.split_once(':') {
                    pairs.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
                }
            }
        } else {
            let keys = own_property_keys(vm, host, init)?;
            for key in keys {
                let Some(sid) = key.as_string() else {
                    continue;
                };
                let key_text = vm.heap.strings.to_rust_string_lossy(sid);
                let atom = vm.intern(&key_text);
                let value = get_property(vm, host, init, atom)?;
                let value_text = value_to_string(vm, host, value)?;
                pairs.push((key_text.trim().to_ascii_lowercase(), value_text));
            }
        }
    } else if !init.is_undefined() && !init.is_null() {
        let text = value_to_string(vm, host, init)?;
        for line in text.split(|c| c == '\r' || c == '\n') {
            if line.is_empty() {
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                pairs.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
            }
        }
    }
    new_headers_object(vm, host, &pairs)
}

fn headers_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = headers_from_init(vm, host, arg(args, 0))?;
    Ok(Value::from_object(obj))
}

fn headers_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let value = arg_string(vm, host, args, 1)?;
    let mut pairs = headers_entries(vm, host, obj)?;
    pairs.push((name, value));
    headers_store(vm, host, obj, &pairs)?;
    Ok(Value::UNDEFINED)
}

fn headers_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let mut pairs = headers_entries(vm, host, obj)?;
    pairs.retain(|(k, _)| *k != name);
    headers_store(vm, host, obj, &pairs)?;
    Ok(Value::UNDEFINED)
}

fn headers_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let pairs = headers_entries(vm, host, obj)?;
    let values: Vec<String> = pairs
        .into_iter()
        .filter(|(k, _)| *k == name)
        .map(|(_, v)| v)
        .collect();
    if values.is_empty() {
        Ok(Value::NULL)
    } else {
        let joined = values.join(", ");
        Ok(str_value(vm, &joined))
    }
}

fn headers_get_set_cookie(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let pairs = headers_entries(vm, host, obj)?;
    let values: Vec<Value> = pairs
        .into_iter()
        .filter(|(k, _)| k == "set-cookie")
        .map(|(_, v)| str_value(vm, &v))
        .collect();
    Ok(make_js_array(vm, host, &values, None))
}

fn headers_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let pairs = headers_entries(vm, host, obj)?;
    Ok(bool_val(pairs.iter().any(|(k, _)| *k == name)))
}

fn headers_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let value = arg_string(vm, host, args, 1)?;
    let mut pairs = headers_entries(vm, host, obj)?;
    let mut out = Vec::with_capacity(pairs.len() + 1);
    let mut inserted = false;
    for (k, v) in pairs.drain(..) {
        if k == name {
            if !inserted {
                out.push((name.clone(), value.clone()));
                inserted = true;
            }
        } else {
            out.push((k, v));
        }
    }
    if !inserted {
        out.push((name, value));
    }
    headers_store(vm, host, obj, &out)?;
    Ok(Value::UNDEFINED)
}

fn headers_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(type_error("callback is not a function"));
    }
    let this_arg = arg(args, 1);
    let pairs = headers_entries(vm, host, obj)?;
    for (k, v) in pairs {
        let key_val = str_value(vm, &k);
        let value_val = str_value(vm, &v);
        vm.call_value(callback, this_arg, &[value_val, key_val, this], host)?;
    }
    Ok(Value::UNDEFINED)
}

fn headers_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let pairs = headers_entries(vm, host, obj)?;
    let mut items = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        let key_val = str_value(vm, &k);
        let value_val = str_value(vm, &v);
        match kind {
            0 => items.push(key_val),
            1 => items.push(value_val),
            _ => {
                let pair = make_js_array(vm, host, &[key_val, value_val], None);
                items.push(pair);
            }
        }
    }
    make_iterator(vm, host, items)
}

fn headers_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    headers_iterator(vm, host, this, 0)
}

fn headers_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    headers_iterator(vm, host, this, 1)
}

fn headers_entries_iter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    headers_iterator(vm, host, this, 2)
}

fn install_headers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.headers = Some(proto));
    install_ctor(vm, host, "Headers", proto, headers_ctor);
    install_method(vm, host, proto, "append", headers_append);
    install_method(vm, host, proto, "delete", headers_delete);
    install_method(vm, host, proto, "get", headers_get);
    install_method(vm, host, proto, "getSetCookie", headers_get_set_cookie);
    install_method(vm, host, proto, "has", headers_has);
    install_method(vm, host, proto, "set", headers_set);
    install_method(vm, host, proto, "forEach", headers_for_each);
    install_method(vm, host, proto, "keys", headers_keys);
    install_method(vm, host, proto, "values", headers_values);
    install_method(vm, host, proto, "entries", headers_entries_iter);
    install_symbol_method(vm, host, proto, "iterator", headers_entries_iter);
}

// Request

fn request_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "Request")?;
    let obj = new_object_with_proto(vm, proto);
    let input = arg(args, 0);
    let init = arg(args, 1);
    let mut method = "GET".to_owned();
    let mut url = String::new();
    let mut headers = new_headers_object(vm, host, &[])?;
    let mut body_bytes: Vec<u8> = Vec::new();
    if let Some(input_id) = input.as_object() {
        let is_req = get_hidden(vm, host, input_id, "__ks_req")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false);
        if is_req {
            method = get_prop_str(vm, host, input, "method");
            if method.is_empty() {
                method = "GET".to_owned();
            }
            url = get_prop_str(vm, host, input, "url");
            if let Ok(h) = get_prop_named(vm, host, input, "headers")
                && h.is_object()
            {
                headers = h.as_object().unwrap();
            }
            if let Ok(bytes_val) = get_hidden(vm, host, input_id, "__ks_body_bytes") {
                body_bytes = js_array_to_bytes(vm, host, bytes_val)?;
            }
        } else {
            url = value_to_string(vm, host, input)?;
        }
    } else if !input.is_undefined() && !input.is_null() {
        url = value_to_string(vm, host, input)?;
    }
    if init.is_object() {
        if let Ok(m) = get_prop_named(vm, host, init, "method")
            && !m.is_undefined()
        {
            method = value_to_string(vm, host, m)?.to_uppercase();
        }
        if let Ok(h) = get_prop_named(vm, host, init, "headers")
            && !h.is_undefined()
        {
            headers = headers_from_init(vm, host, h)?;
        }
        if let Ok(b) = get_prop_named(vm, host, init, "body")
            && !b.is_nullish()
        {
            body_bytes = body_to_bytes(vm, host, b)?;
        }
    }
    let resolved = with_state(|s| {
        s.resolve_url(&url)
            .map(|u| u.to_string())
            .unwrap_or(url.clone())
    });
    define_str_prop(vm, host, obj, "method", &method);
    define_str_prop(vm, host, obj, "url", &resolved);
    define_prop(vm, host, obj, "headers", Value::from_object(headers));
    define_str_prop(vm, host, obj, "mode", "cors");
    define_str_prop(vm, host, obj, "credentials", "same-origin");
    define_str_prop(vm, host, obj, "cache", "default");
    define_str_prop(vm, host, obj, "redirect", "follow");
    define_str_prop(vm, host, obj, "referrer", "about:client");
    define_str_prop(vm, host, obj, "integrity", "");
    define_prop(vm, host, obj, "keepalive", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_req", Value::TRUE);
    define_hidden_str(vm, host, obj, "__ks_url", &resolved);
    let body_arr = bytes_to_js_array(vm, host, &body_bytes);
    define_hidden(vm, host, obj, "__ks_body_bytes", body_arr);
    Ok(Value::from_object(obj))
}

fn request_body_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Vec<u8>, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_body_bytes")?;
    js_array_to_bytes(vm, host, value)
}

fn request_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = request_body_bytes(vm, host, this)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let value = str_value(vm, &text);
    promise_resolve(vm, host, value)
}

fn request_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = request_body_bytes(vm, host, this)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    match json_parse(vm, host, &text) {
        Ok(value) => promise_resolve(vm, host, value),
        Err(_) => {
            let __r = str_value(vm, "SyntaxError");
            promise_reject(vm, host, __r)
        }
    }
}

fn request_array_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = request_body_bytes(vm, host, this)?;
    let view = make_uint8_array(vm, host, &bytes)?;
    let buffer = get_prop_named(vm, host, view, "buffer")?;
    promise_resolve(vm, host, buffer)
}

fn request_blob(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = request_body_bytes(vm, host, this)?;
    let blob = new_blob_object(vm, host, &bytes, "")?;
    promise_resolve(vm, host, Value::from_object(blob))
}

fn request_clone(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "Request");
    vm.construct_value_with_target(host, ctor, &[this], ctor)
}

fn install_request(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.request = Some(proto));
    install_ctor(vm, host, "Request", proto, request_ctor);
    install_method(vm, host, proto, "text", request_text);
    install_method(vm, host, proto, "json", request_json);
    install_method(vm, host, proto, "arrayBuffer", request_array_buffer);
    install_method(vm, host, proto, "blob", request_blob);
    install_method(vm, host, proto, "clone", request_clone);
}

// Response

fn status_text_for(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

fn new_response_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    url: &str,
    status: u16,
    status_text: &str,
    header_pairs: &[(String, String)],
    body: &[u8],
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "Response")?;
    let obj = new_object_with_proto(vm, proto);
    let headers = new_headers_object(vm, host, header_pairs)?;
    define_prop(vm, host, obj, "status", Value::from_u32(u32::from(status)));
    define_str_prop(vm, host, obj, "statusText", status_text);
    define_prop(vm, host, obj, "ok", bool_val((200..300).contains(&status)));
    define_str_prop(vm, host, obj, "url", url);
    define_prop(vm, host, obj, "headers", Value::from_object(headers));
    define_prop(vm, host, obj, "redirected", Value::FALSE);
    define_str_prop(vm, host, obj, "type", "default");
    define_prop(vm, host, obj, "bodyUsed", Value::FALSE);
    let body_arr = bytes_to_js_array(vm, host, body);
    define_hidden(vm, host, obj, "__ks_body_bytes", body_arr);
    Ok(obj)
}

fn response_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let body = arg(args, 0);
    let init = arg(args, 1);
    let status = if init.is_object() {
        match get_prop_named(vm, host, init, "status") {
            Ok(v) if !v.is_undefined() => value_to_number(vm, host, v).unwrap_or(200.0) as u16,
            _ => 200,
        }
    } else {
        200
    };
    let status_text = if init.is_object() {
        get_prop_str(vm, host, init, "statusText")
    } else {
        String::new()
    };
    let header_pairs = if init.is_object() {
        match get_prop_named(vm, host, init, "headers") {
            Ok(h) if !h.is_undefined() => {
                let headers_obj = headers_from_init(vm, host, h)?;
                headers_entries(vm, host, headers_obj)?
            }
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let bytes = body_to_bytes(vm, host, body)?;
    let obj = new_response_object(vm, host, "", status, &status_text, &header_pairs, &bytes)?;
    Ok(Value::from_object(obj))
}

fn response_body_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Vec<u8>, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_body_bytes")?;
    js_array_to_bytes(vm, host, value)
}

fn response_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let value = str_value(vm, &text);
    promise_resolve(vm, host, value)
}

fn response_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    match json_parse(vm, host, &text) {
        Ok(value) => promise_resolve(vm, host, value),
        Err(_) => {
            let __r = str_value(vm, "SyntaxError");
            promise_reject(vm, host, __r)
        }
    }
}

fn response_array_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let view = make_uint8_array(vm, host, &bytes)?;
    let buffer = get_prop_named(vm, host, view, "buffer")?;
    promise_resolve(vm, host, buffer)
}

fn response_blob(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let content_type = {
        let headers = get_prop_named(vm, host, this, "headers")?;
        let headers_obj = headers.as_object();
        if let Some(hid) = headers_obj {
            let pairs = headers_entries(vm, host, hid)?;
            pairs
                .into_iter()
                .find(|(k, _)| k == "content-type")
                .map(|(_, v)| v)
                .unwrap_or_default()
        } else {
            String::new()
        }
    };
    let blob = new_blob_object(vm, host, &bytes, &content_type)?;
    promise_resolve(vm, host, Value::from_object(blob))
}

fn response_clone(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let bytes = response_body_bytes(vm, host, this)?;
    let url = get_prop_str(vm, host, this, "url");
    let status = {
        let __v = get_prop_named(vm, host, this, "status")?;
        value_to_number(vm, host, __v)
    }
    .unwrap_or(200.0) as u16;
    let status_text = get_prop_str(vm, host, this, "statusText");
    let header_pairs = match get_prop_named(vm, host, this, "headers") {
        Ok(h) if h.is_object() => headers_entries(vm, host, h.as_object().unwrap())?,
        _ => Vec::new(),
    };
    let _ = obj;
    let clone = new_response_object(vm, host, &url, status, &status_text, &header_pairs, &bytes)?;
    Ok(Value::from_object(clone))
}

fn response_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let view = make_uint8_array(vm, host, &bytes)?;
    promise_resolve(vm, host, view)
}

fn response_static_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = arg(args, 0);
    let init = arg(args, 1);
    let text = match json_stringify(vm, host, data) {
        Some(text) => text,
        None => value_to_string(vm, host, data)?,
    };
    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    if init.is_object()
        && let Ok(h) = get_prop_named(vm, host, init, "headers")
        && !h.is_undefined()
    {
        let headers_obj = headers_from_init(vm, host, h)?;
        for pair in headers_entries(vm, host, headers_obj)? {
            if pair.0 != "content-type" {
                headers.push(pair);
            }
        }
    }
    let status = if init.is_object() {
        match get_prop_named(vm, host, init, "status") {
            Ok(v) if !v.is_undefined() => value_to_number(vm, host, v).unwrap_or(200.0) as u16,
            _ => 200,
        }
    } else {
        200
    };
    let status_text = if init.is_object() {
        get_prop_str(vm, host, init, "statusText")
    } else {
        String::new()
    };
    let obj = new_response_object(
        vm,
        host,
        "",
        status,
        &status_text,
        &headers,
        text.as_bytes(),
    )?;
    Ok(Value::from_object(obj))
}

fn response_static_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = new_response_object(vm, host, "", 0, "", &[], &[])?;
    Ok(Value::from_object(obj))
}

fn response_static_redirect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let url = arg_string(vm, host, args, 0)?;
    let status = if arg(args, 1).is_undefined() {
        302u16
    } else {
        value_to_number(vm, host, arg(args, 1)).unwrap_or(302.0) as u16
    };
    let headers = vec![("location".to_owned(), url.clone())];
    let obj = new_response_object(
        vm,
        host,
        &url,
        status,
        status_text_for(status),
        &headers,
        &[],
    )?;
    Ok(Value::from_object(obj))
}

fn install_response(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.response = Some(proto));
    let ctor = install_ctor(vm, host, "Response", proto, response_ctor);
    install_method(vm, host, proto, "text", response_text);
    install_method(vm, host, proto, "json", response_json);
    install_method(vm, host, proto, "arrayBuffer", response_array_buffer);
    install_method(vm, host, proto, "blob", response_blob);
    install_method(vm, host, proto, "clone", response_clone);
    install_method(vm, host, proto, "bytes", response_bytes);
    install_method(vm, host, ctor, "json", response_static_json);
    install_method(vm, host, ctor, "error", response_static_error);
    install_method(vm, host, ctor, "redirect", response_static_redirect);
}

fn fetch_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg(args, 0);
    let init = arg(args, 1);
    let mut method = "GET".to_owned();
    let mut raw_url = String::new();
    if let Some(id) = input.as_object() {
        let is_req = get_hidden(vm, host, id, "__ks_req")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false);
        if is_req {
            method = get_prop_str(vm, host, input, "method");
            raw_url = get_prop_str(vm, host, input, "url");
        } else {
            raw_url = value_to_string(vm, host, input)?;
        }
    } else if !input.is_undefined() && !input.is_null() {
        raw_url = value_to_string(vm, host, input)?;
    }
    if init.is_object() {
        if let Ok(m) = get_prop_named(vm, host, init, "method")
            && !m.is_undefined()
        {
            method = value_to_string(vm, host, m)?.to_uppercase();
        }
        if let Ok(signal) = get_prop_named(vm, host, init, "signal")
            && signal.is_object()
            && get_prop_bool(vm, host, signal, "aborted")
        {
            let reason = get_prop_named(vm, host, signal, "reason").unwrap_or(Value::UNDEFINED);
            return promise_reject(vm, host, reason);
        }
    }
    if method.is_empty() {
        method = "GET".to_owned();
    }
    let resolved = with_state(|s| {
        s.resolve_url(&raw_url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| raw_url.clone())
    });
    let response = with_state_mut(|s| s.fetch_resource(&method, &resolved));
    let (status, status_text, header_pairs, body) = match response {
        Some(resp) => {
            let mut headers = Vec::new();
            if !resp.content_type.is_empty() {
                headers.push(("content-type".to_owned(), resp.content_type));
            }
            (
                resp.status,
                status_text_for(resp.status).to_owned(),
                headers,
                resp.body,
            )
        }
        None => (404u16, "Not Found".to_owned(), Vec::new(), Vec::new()),
    };
    let obj = new_response_object(
        vm,
        host,
        &resolved,
        status,
        &status_text,
        &header_pairs,
        &body,
    )?;
    promise_resolve(vm, host, Value::from_object(obj))
}

// XMLHttpRequest

fn xhr_dispatch(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId, event_type: &str) {
    let event = create_event_obj(vm, host, "Event", event_type, false, false);
    let _ = dispatch_object_event(vm, host, obj, event);
}

fn xhr_apply_response(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    response: Option<crate::state::FetchResponse>,
    url: &str,
) -> Result<(), JsError> {
    let (status, status_text, headers, body) = match response {
        Some(resp) => {
            let mut headers = Vec::new();
            if !resp.content_type.is_empty() {
                headers.push(("content-type".to_owned(), resp.content_type));
            }
            (
                resp.status,
                status_text_for(resp.status).to_owned(),
                headers,
                resp.body,
            )
        }
        None => (404u16, "Not Found".to_owned(), Vec::new(), Vec::new()),
    };
    let text = String::from_utf8_lossy(&body).into_owned();
    let response_type = get_prop_str(vm, host, Value::from_object(obj), "responseType");
    let response_value = match response_type.as_str() {
        "json" => json_parse(vm, host, &text).unwrap_or(Value::NULL),
        "arraybuffer" => {
            let view = make_uint8_array(vm, host, &body)?;
            get_prop_named(vm, host, view, "buffer").unwrap_or(Value::NULL)
        }
        "blob" => {
            let content_type = headers
                .iter()
                .find(|(k, _)| k == "content-type")
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let blob = new_blob_object(vm, host, &body, &content_type)?;
            Value::from_object(blob)
        }
        _ => str_value(vm, &text),
    };
    let this = Value::from_object(obj);
    let _ = set_prop_named(vm, host, this, "status", Value::from_u32(u32::from(status)));
    let status_text_val = str_value(vm, &status_text);
    let _ = set_prop_named(vm, host, this, "statusText", status_text_val);
    let response_url_val = str_value(vm, url);
    let _ = set_prop_named(vm, host, this, "responseURL", response_url_val);
    if response_type.is_empty() || response_type == "text" {
        let text_val = str_value(vm, &text);
        let _ = set_prop_named(vm, host, this, "responseText", text_val);
    }
    let _ = set_prop_named(vm, host, this, "response", response_value);
    let mut flat = Vec::with_capacity(headers.len() * 2);
    for (k, v) in &headers {
        flat.push(k.clone());
        flat.push(v.clone());
    }
    set_hidden_string_array(vm, host, obj, "__ks_resp_headers", &flat)?;
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(4));
    Ok(())
}

fn xhr_finish_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<(), JsError> {
    if {
        let __v = get_hidden(vm, host, obj, "__ks_aborted")?;
        to_bool(vm, __v)
    } {
        return Ok(());
    }
    let method =
        get_hidden_string(vm, host, obj, "__ks_method")?.unwrap_or_else(|| "GET".to_owned());
    let url = get_hidden_string(vm, host, obj, "__ks_url")?.unwrap_or_default();
    let resolved = with_state(|s| {
        s.resolve_url(&url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| url.clone())
    });
    let response = with_state_mut(|s| s.fetch_resource(&method, &resolved));
    xhr_apply_response(vm, host, obj, response, &resolved)?;
    xhr_dispatch(vm, host, obj, "readystatechange");
    xhr_dispatch(vm, host, obj, "load");
    xhr_dispatch(vm, host, obj, "loadend");
    Ok(())
}

fn xhr_finish_callback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(obj) = arg(args, 0).as_object() {
        xhr_finish_object(vm, host, obj)?;
    }
    Ok(Value::UNDEFINED)
}

fn xhr_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "XMLHttpRequest")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "readyState", Value::from_i32(0));
    define_prop(vm, host, obj, "status", Value::from_i32(0));
    define_str_prop(vm, host, obj, "statusText", "");
    define_str_prop(vm, host, obj, "responseText", "");
    define_str_prop(vm, host, obj, "response", "");
    define_str_prop(vm, host, obj, "responseURL", "");
    define_str_prop(vm, host, obj, "responseType", "");
    define_prop(vm, host, obj, "timeout", Value::from_i32(0));
    define_prop(vm, host, obj, "withCredentials", Value::FALSE);
    for name in [
        "onreadystatechange",
        "onload",
        "onerror",
        "onloadend",
        "onprogress",
        "onabort",
        "ontimeout",
        "onloadstart",
    ] {
        define_prop(vm, host, obj, name, Value::NULL);
    }
    define_hidden_str(vm, host, obj, "__ks_method", "GET");
    define_hidden_str(vm, host, obj, "__ks_url", "");
    define_hidden(vm, host, obj, "__ks_async", Value::TRUE);
    define_hidden(vm, host, obj, "__ks_aborted", Value::FALSE);
    let __req_headers = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_req_headers", __req_headers);
    let __resp_headers = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_resp_headers", __resp_headers);
    Ok(Value::from_object(obj))
}

fn xhr_open(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let method = arg_string(vm, host, args, 0)?.to_uppercase();
    let url = arg_string(vm, host, args, 1)?;
    if with_state(|s| s.resolve_url(&url)).is_none() {
        return Err(throw_dom_exception(vm, host, "SyntaxError", "Invalid URL"));
    }
    let is_async = if arg(args, 2).is_undefined() {
        true
    } else {
        to_bool(vm, arg(args, 2))
    };
    let method_val = str_value(vm, &method);
    let url_val = str_value(vm, &url);
    set_hidden(vm, host, obj, "__ks_method", method_val)?;
    set_hidden(vm, host, obj, "__ks_url", url_val)?;
    set_hidden(vm, host, obj, "__ks_async", bool_val(is_async))?;
    set_hidden(vm, host, obj, "__ks_aborted", Value::FALSE)?;
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(1));
    let _ = set_prop_named(vm, host, this, "status", Value::from_i32(0));
    let __empty = str_value(vm, "");
    let _ = set_prop_named(vm, host, this, "statusText", __empty);
    let __empty2 = str_value(vm, "");
    let _ = set_prop_named(vm, host, this, "responseText", __empty2);
    let __empty3 = str_value(vm, "");
    let _ = set_prop_named(vm, host, this, "response", __empty3);
    xhr_dispatch(vm, host, obj, "readystatechange");
    Ok(Value::UNDEFINED)
}

fn xhr_set_request_header(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let value = arg_string(vm, host, args, 1)?;
    let mut flat = get_hidden_string_array(vm, host, obj, "__ks_req_headers")?;
    flat.push(name);
    flat.push(value);
    set_hidden_string_array(vm, host, obj, "__ks_req_headers", &flat)?;
    Ok(Value::UNDEFINED)
}

fn xhr_send(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ready = get_prop_named(vm, host, this, "readyState")?
        .as_i32()
        .unwrap_or(0);
    if ready != 1 {
        return Err(JsError::new(ErrorKind::Error, "InvalidStateError"));
    }
    let is_async = {
        let __v = get_hidden(vm, host, obj, "__ks_async")?;
        to_bool(vm, __v)
    };
    if is_async {
        let deliver = registry_get(vm, host, "xhrFinish")?;
        let _ = timer_schedule(vm, 0.0, None, deliver, vec![this], false);
    } else {
        xhr_finish_object(vm, host, obj)?;
    }
    Ok(Value::UNDEFINED)
}

fn xhr_abort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_aborted", Value::TRUE)?;
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(0));
    xhr_dispatch(vm, host, obj, "abort");
    xhr_dispatch(vm, host, obj, "loadend");
    Ok(Value::UNDEFINED)
}

fn xhr_get_response_header(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let flat = get_hidden_string_array(vm, host, obj, "__ks_resp_headers")?;
    let mut i = 0;
    while i + 1 < flat.len() {
        if flat[i] == name {
            let value = str_value(vm, &flat[i + 1]);
            return Ok(value);
        }
        i += 2;
    }
    Ok(Value::NULL)
}

fn xhr_get_all_response_headers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let flat = get_hidden_string_array(vm, host, obj, "__ks_resp_headers")?;
    let mut out = String::new();
    let mut i = 0;
    while i + 1 < flat.len() {
        out.push_str(&flat[i]);
        out.push_str(": ");
        out.push_str(&flat[i + 1]);
        out.push_str("\r\n");
        i += 2;
    }
    Ok(str_value(vm, &out))
}

fn xhr_override_mime_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let mime = arg_string(vm, host, args, 0)?;
    let value = str_value(vm, &mime);
    set_hidden(vm, host, obj, "__ks_mime", value)?;
    Ok(Value::UNDEFINED)
}

fn install_xhr(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    with_state_mut(|s| s.protos.xhr = Some(proto));
    let ctor = install_ctor(vm, host, "XMLHttpRequest", proto, xhr_ctor);
    install_method(vm, host, proto, "open", xhr_open);
    install_method(vm, host, proto, "setRequestHeader", xhr_set_request_header);
    install_method(vm, host, proto, "send", xhr_send);
    install_method(vm, host, proto, "abort", xhr_abort);
    install_method(
        vm,
        host,
        proto,
        "getResponseHeader",
        xhr_get_response_header,
    );
    install_method(
        vm,
        host,
        proto,
        "getAllResponseHeaders",
        xhr_get_all_response_headers,
    );
    install_method(vm, host, proto, "overrideMimeType", xhr_override_mime_type);
    for (name, value) in [
        ("UNSENT", 0),
        ("OPENED", 1),
        ("HEADERS_RECEIVED", 2),
        ("LOADING", 3),
        ("DONE", 4),
    ] {
        install_data(
            vm,
            host,
            ctor,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            proto,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }
    let finish = {
        let __a = vm.intern("__ks_xhrFinish");
        vm.register_native(__a, xhr_finish_callback)
    };
    let _ = registry_set(vm, host, "xhrFinish", finish);
}

// FormData

fn form_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<(String, Value)>, JsError> {
    let array = get_hidden(vm, host, obj, "__ks_entries")?;
    if !array.is_object() {
        return Ok(Vec::new());
    }
    let len = array_len(vm, host, array);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let pair = get_element(vm, host, array, Value::from_i32(i as i32))?;
        let name_val = get_element(vm, host, pair, Value::from_i32(0))?;
        let value = get_element(vm, host, pair, Value::from_i32(1))?;
        let name = value_to_string(vm, host, name_val)?;
        out.push((name, value));
    }
    Ok(out)
}

fn form_store(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    entries: &[(String, Value)],
) -> Result<(), JsError> {
    let mut pairs = Vec::with_capacity(entries.len());
    for (name, value) in entries {
        let name_val = str_value(vm, name);
        let pair = make_js_array(vm, host, &[name_val, *value], None);
        pairs.push(pair);
    }
    let array = make_js_array(vm, host, &pairs, None);
    set_hidden(vm, host, obj, "__ks_entries", array)
}

fn form_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Value, JsError> {
    if value.is_object() {
        return Ok(value);
    }
    let text = value_to_string(vm, host, value)?;
    Ok(str_value(vm, &text))
}

fn formdata_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "FormData")?;
    let obj = new_object_with_proto(vm, proto);
    let array = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_entries", array);
    Ok(Value::from_object(obj))
}

fn formdata_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let value = form_value(vm, host, arg(args, 1))?;
    let mut entries = form_entries(vm, host, obj)?;
    entries.push((name, value));
    form_store(vm, host, obj, &entries)?;
    Ok(Value::UNDEFINED)
}

fn formdata_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let value = form_value(vm, host, arg(args, 1))?;
    let entries = form_entries(vm, host, obj)?;
    let mut out = Vec::with_capacity(entries.len() + 1);
    let mut inserted = false;
    for (k, v) in entries {
        if k == name {
            if !inserted {
                out.push((name.clone(), value));
                inserted = true;
            }
        } else {
            out.push((k, v));
        }
    }
    if !inserted {
        out.push((name, value));
    }
    form_store(vm, host, obj, &out)?;
    Ok(Value::UNDEFINED)
}

fn formdata_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let mut entries = form_entries(vm, host, obj)?;
    entries.retain(|(k, _)| *k != name);
    form_store(vm, host, obj, &entries)?;
    Ok(Value::UNDEFINED)
}

fn formdata_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let entries = form_entries(vm, host, obj)?;
    for (k, v) in entries {
        if k == name {
            return Ok(v);
        }
    }
    Ok(Value::NULL)
}

fn formdata_get_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let entries = form_entries(vm, host, obj)?;
    let items: Vec<Value> = entries
        .into_iter()
        .filter(|(k, _)| *k == name)
        .map(|(_, v)| v)
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn formdata_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let entries = form_entries(vm, host, obj)?;
    Ok(bool_val(entries.iter().any(|(k, _)| *k == name)))
}

fn formdata_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(type_error("callback is not a function"));
    }
    let this_arg = arg(args, 1);
    let entries = form_entries(vm, host, obj)?;
    for (k, v) in entries {
        let key_val = str_value(vm, &k);
        vm.call_value(callback, this_arg, &[v, key_val, this], host)?;
    }
    Ok(Value::UNDEFINED)
}

fn formdata_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let entries = form_entries(vm, host, obj)?;
    let mut items = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        let key_val = str_value(vm, &k);
        match kind {
            0 => items.push(key_val),
            1 => items.push(v),
            _ => {
                let pair = make_js_array(vm, host, &[key_val, v], None);
                items.push(pair);
            }
        }
    }
    make_iterator(vm, host, items)
}

fn formdata_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    formdata_iterator(vm, host, this, 0)
}

fn formdata_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    formdata_iterator(vm, host, this, 1)
}

fn formdata_entries_iter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    formdata_iterator(vm, host, this, 2)
}

fn install_form_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "FormData", proto, formdata_ctor);
    install_method(vm, host, proto, "append", formdata_append);
    install_method(vm, host, proto, "set", formdata_set);
    install_method(vm, host, proto, "delete", formdata_delete);
    install_method(vm, host, proto, "get", formdata_get);
    install_method(vm, host, proto, "getAll", formdata_get_all);
    install_method(vm, host, proto, "has", formdata_has);
    install_method(vm, host, proto, "forEach", formdata_for_each);
    install_method(vm, host, proto, "keys", formdata_keys);
    install_method(vm, host, proto, "values", formdata_values);
    install_method(vm, host, proto, "entries", formdata_entries_iter);
    install_symbol_method(vm, host, proto, "iterator", formdata_entries_iter);
}

// Blob, File, FileReader

fn collect_blob_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parts: Value,
) -> Result<Vec<u8>, JsError> {
    let mut out = Vec::new();
    if parts.is_nullish() {
        return Ok(out);
    }
    let mut append_part = |vm: &mut Vm,
                           host: &mut dyn HostHooks<Vm>,
                           part: Value,
                           out: &mut Vec<u8>|
     -> Result<(), JsError> {
        if part.is_string() {
            let text = value_to_string(vm, host, part)?;
            out.extend_from_slice(text.as_bytes());
            return Ok(());
        }
        if let Some(id) = part.as_object() {
            if let Ok(bytes) = get_hidden(vm, host, id, "__ks_blob_bytes")
                && bytes.is_object()
            {
                let data = js_array_to_bytes(vm, host, bytes)?;
                out.extend_from_slice(&data);
                return Ok(());
            }
            let kind = vm.heap.kind_of(id);
            if matches!(kind, ObjectKind::ArrayBuffer | ObjectKind::TypedArray) {
                let data = read_bytes_value(vm, host, part)?;
                out.extend_from_slice(&data);
                return Ok(());
            }
        }
        let text = value_to_string(vm, host, part)?;
        out.extend_from_slice(text.as_bytes());
        Ok(())
    };
    if is_array_value(vm, host, parts) {
        let len = array_len(vm, host, parts);
        for i in 0..len {
            let part = get_element(vm, host, parts, Value::from_i32(i as i32))?;
            append_part(vm, host, part, &mut out)?;
        }
    } else {
        append_part(vm, host, parts, &mut out)?;
    }
    Ok(out)
}

fn new_blob_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    bytes: &[u8],
    content_type: &str,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "Blob")?;
    let obj = new_object_with_proto(vm, proto);
    let type_text = content_type.to_ascii_lowercase();
    define_str_prop(vm, host, obj, "type", &type_text);
    define_prop(vm, host, obj, "size", Value::from_u32(bytes.len() as u32));
    let data = bytes_to_js_array(vm, host, bytes);
    define_hidden(vm, host, obj, "__ks_blob_bytes", data);
    Ok(obj)
}

fn blob_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parts = arg(args, 0);
    let options = arg(args, 1);
    let bytes = collect_blob_parts(vm, host, parts)?;
    let content_type = init_string(vm, host, options, "type", "")?;
    let content_type_text = value_to_string(vm, host, content_type)?;
    let obj = new_blob_object(vm, host, &bytes, &content_type_text)?;
    Ok(Value::from_object(obj))
}

fn file_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parts = arg(args, 0);
    let name = arg_string(vm, host, args, 1)?;
    let options = arg(args, 2);
    let bytes = collect_blob_parts(vm, host, parts)?;
    let content_type = init_string(vm, host, options, "type", "")?;
    let content_type_text = value_to_string(vm, host, content_type)?;
    let last_modified = init_number(vm, host, options, "lastModified", 0.0)?;
    let proto = proto_of_global(vm, host, "File")?;
    let obj = new_object_with_proto(vm, proto);
    let type_text = content_type_text.to_ascii_lowercase();
    define_str_prop(vm, host, obj, "name", &name);
    define_prop(
        vm,
        host,
        obj,
        "lastModified",
        Value::from_number(last_modified),
    );
    define_str_prop(vm, host, obj, "type", &type_text);
    define_prop(vm, host, obj, "size", Value::from_u32(bytes.len() as u32));
    let data = bytes_to_js_array(vm, host, &bytes);
    define_hidden(vm, host, obj, "__ks_blob_bytes", data);
    Ok(Value::from_object(obj))
}

fn blob_bytes_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Vec<u8>, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_blob_bytes")?;
    js_array_to_bytes(vm, host, value)
}

fn blob_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = blob_bytes_of(vm, host, this)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let value = str_value(vm, &text);
    promise_resolve(vm, host, value)
}

fn blob_array_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = blob_bytes_of(vm, host, this)?;
    let view = make_uint8_array(vm, host, &bytes)?;
    let buffer = get_prop_named(vm, host, view, "buffer")?;
    promise_resolve(vm, host, buffer)
}

fn blob_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = blob_bytes_of(vm, host, this)?;
    let view = make_uint8_array(vm, host, &bytes)?;
    promise_resolve(vm, host, view)
}

fn blob_slice(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let bytes = blob_bytes_of(vm, host, this)?;
    let len = bytes.len() as i64;
    let start_raw = if arg(args, 0).is_undefined() {
        0.0
    } else {
        value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0)
    };
    let end_raw = if arg(args, 1).is_undefined() {
        len as f64
    } else {
        value_to_number(vm, host, arg(args, 1)).unwrap_or(len as f64)
    };
    let mut start = start_raw as i64;
    let mut end = end_raw as i64;
    if start < 0 {
        start = (len + start).max(0);
    }
    if end < 0 {
        end = (len + end).max(0);
    }
    let start = start.clamp(0, len) as usize;
    let end = end.clamp(0, len) as usize;
    let slice: &[u8] = if start <= end {
        &bytes[start..end]
    } else {
        &[]
    };
    let content_type = opt_string(vm, host, args, 2)?.unwrap_or_default();
    let blob = new_blob_object(vm, host, slice, &content_type)?;
    Ok(Value::from_object(blob))
}

fn install_blob(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let blob_proto = make_proto(vm, None);
    install_ctor(vm, host, "Blob", blob_proto, blob_ctor);
    install_method(vm, host, blob_proto, "text", blob_text);
    install_method(vm, host, blob_proto, "arrayBuffer", blob_array_buffer);
    install_method(vm, host, blob_proto, "bytes", blob_bytes);
    install_method(vm, host, blob_proto, "slice", blob_slice);
    let file_proto = make_proto(vm, Some(blob_proto));
    install_ctor(vm, host, "File", file_proto, file_ctor);
}

fn filereader_read(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    mode: &str,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let blob = arg(args, 0);
    let bytes = body_to_bytes(vm, host, blob)?;
    let result = match mode {
        "text" => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            str_value(vm, &text)
        }
        "dataurl" => {
            let content_type = if blob.is_object() {
                let t = get_prop_str(vm, host, blob, "type");
                if t.is_empty() {
                    "application/octet-stream".to_owned()
                } else {
                    t
                }
            } else {
                "application/octet-stream".to_owned()
            };
            let encoded = format!("data:{content_type};base64,{}", base64_encode(&bytes));
            str_value(vm, &encoded)
        }
        "arraybuffer" => {
            let view = make_uint8_array(vm, host, &bytes)?;
            get_prop_named(vm, host, view, "buffer").unwrap_or(Value::NULL)
        }
        _ => {
            let text: String = bytes.into_iter().map(|b| b as char).collect();
            str_value(vm, &text)
        }
    };
    let _ = set_prop_named(vm, host, this, "result", result);
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(2));
    xhr_dispatch(vm, host, obj, "load");
    xhr_dispatch(vm, host, obj, "loadend");
    Ok(Value::UNDEFINED)
}

fn filereader_read_as_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    filereader_read(vm, host, this, args, "text")
}

fn filereader_read_as_data_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    filereader_read(vm, host, this, args, "dataurl")
}

fn filereader_read_as_array_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    filereader_read(vm, host, this, args, "arraybuffer")
}

fn filereader_read_as_binary_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    filereader_read(vm, host, this, args, "binary")
}

fn filereader_abort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(0));
    xhr_dispatch(vm, host, obj, "abort");
    xhr_dispatch(vm, host, obj, "loadend");
    Ok(Value::UNDEFINED)
}

fn install_file_reader(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    install_ctor(vm, host, "FileReader", proto, file_reader_ctor);
    install_method(vm, host, proto, "readAsText", filereader_read_as_text);
    install_method(
        vm,
        host,
        proto,
        "readAsDataURL",
        filereader_read_as_data_url,
    );
    install_method(
        vm,
        host,
        proto,
        "readAsArrayBuffer",
        filereader_read_as_array_buffer,
    );
    install_method(
        vm,
        host,
        proto,
        "readAsBinaryString",
        filereader_read_as_binary_string,
    );
    install_method(vm, host, proto, "abort", filereader_abort);
}

fn file_reader_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "FileReader")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "readyState", Value::from_i32(0));
    define_prop(vm, host, obj, "result", Value::NULL);
    define_prop(vm, host, obj, "error", Value::NULL);
    for name in [
        "onload",
        "onloadend",
        "onerror",
        "onloadstart",
        "onprogress",
        "onabort",
    ] {
        define_prop(vm, host, obj, name, Value::NULL);
    }
    Ok(Value::from_object(obj))
}

// ---------------------------------------------------------------------------
// navigator and screen
// ---------------------------------------------------------------------------

macro_rules! const_str_getter {
    ($name:ident, $value:expr) => {
        fn $name(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(str_value(vm, $value))
        }
    };
}

macro_rules! const_bool_getter {
    ($name:ident, $value:expr) => {
        fn $name(
            _vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(bool_val($value))
        }
    };
}

macro_rules! const_num_getter {
    ($name:ident, $value:expr) => {
        fn $name(
            _vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(Value::from_number($value))
        }
    };
}

fn nav_user_agent_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let text = with_state(|s| s.user_agent.clone());
    Ok(str_value(vm, &text))
}

fn nav_app_version_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let text = with_state(|s| s.user_agent.clone());
    Ok(str_value(vm, &text))
}

fn nav_languages_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let lang = str_value(vm, "en-US");
    let en = str_value(vm, "en");
    Ok(make_js_array(vm, host, &[lang, en], None))
}

fn nav_send_beacon(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let url = arg_string(vm, host, args, 0)?;
    if with_state(|s| s.resolve_url(&url)).is_none() {
        return Err(type_error(
            "Failed to execute 'sendBeacon' on 'Navigator': Invalid URL",
        ));
    }
    Ok(Value::FALSE)
}

const_str_getter!(nav_language_getter, "en-US");
const_str_getter!(nav_platform_getter, "Cloudflare Workers");
const_str_getter!(nav_vendor_getter, "Google Inc.");
const_str_getter!(nav_app_name_getter, "Kitesurf");
const_bool_getter!(nav_online_getter, true);
const_bool_getter!(nav_cookie_enabled_getter, true);
const_bool_getter!(nav_webdriver_getter, false);
const_num_getter!(nav_hardware_concurrency_getter, 8.0);
const_num_getter!(nav_device_memory_getter, 8.0);
const_num_getter!(nav_max_touch_points_getter, 0.0);

fn clipboard_write_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    promise_resolve(vm, host, Value::UNDEFINED)
}

fn clipboard_read_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let empty = str_value(vm, "");
    promise_resolve(vm, host, empty)
}

fn install_navigator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "Navigator", proto, illegal_constructor);
    install_accessor(
        vm,
        host,
        proto,
        "userAgent",
        Some(nav_user_agent_getter),
        None,
    );
    install_accessor(vm, host, proto, "language", Some(nav_language_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "languages",
        Some(nav_languages_getter),
        None,
    );
    install_accessor(vm, host, proto, "platform", Some(nav_platform_getter), None);
    install_accessor(vm, host, proto, "vendor", Some(nav_vendor_getter), None);
    install_accessor(vm, host, proto, "appName", Some(nav_app_name_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "appVersion",
        Some(nav_app_version_getter),
        None,
    );
    install_accessor(vm, host, proto, "onLine", Some(nav_online_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "cookieEnabled",
        Some(nav_cookie_enabled_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "webdriver",
        Some(nav_webdriver_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "hardwareConcurrency",
        Some(nav_hardware_concurrency_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "deviceMemory",
        Some(nav_device_memory_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "maxTouchPoints",
        Some(nav_max_touch_points_getter),
        None,
    );
    install_method(vm, host, proto, "sendBeacon", nav_send_beacon);
    let navigator = new_object_with_proto(vm, Some(proto));
    let clipboard = new_object_with_proto(vm, None);
    install_method(vm, host, clipboard, "writeText", clipboard_write_text);
    install_method(vm, host, clipboard, "readText", clipboard_read_text);
    define_prop(
        vm,
        host,
        navigator,
        "clipboard",
        Value::from_object(clipboard),
    );
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "navigator",
        Value::from_object(navigator),
        true,
        true,
        true,
    );
}

fn screen_width_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (w, _) = viewport_size();
    Ok(Value::from_number(w))
}

fn screen_height_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, h) = viewport_size();
    Ok(Value::from_number(h))
}

fn screen_orientation_lock(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    promise_resolve(vm, host, Value::UNDEFINED)
}

fn screen_orientation_unlock(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn install_screen(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "Screen", proto, illegal_constructor);
    install_accessor(vm, host, proto, "width", Some(screen_width_getter), None);
    install_accessor(vm, host, proto, "height", Some(screen_height_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "availWidth",
        Some(screen_width_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "availHeight",
        Some(screen_height_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "colorDepth",
        Some(const_num_getter_24),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "pixelDepth",
        Some(const_num_getter_24),
        None,
    );
    let screen = new_object_with_proto(vm, Some(proto));
    let orientation = new_object_with_proto(vm, None);
    define_prop(vm, host, orientation, "angle", Value::from_i32(0));
    define_str_prop(vm, host, orientation, "type", "landscape-primary");
    install_method(vm, host, orientation, "lock", screen_orientation_lock);
    install_method(vm, host, orientation, "unlock", screen_orientation_unlock);
    define_prop(
        vm,
        host,
        screen,
        "orientation",
        Value::from_object(orientation),
    );
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "screen",
        Value::from_object(screen),
        true,
        true,
        true,
    );
}

fn const_num_getter_24(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_i32(24))
}

// ---------------------------------------------------------------------------
// Window global wiring
// ---------------------------------------------------------------------------

fn viewport_size() -> (f64, f64) {
    with_state(|s| {
        let vp = s.page.doc.viewport();
        (f64::from(vp.width), f64::from(vp.height))
    })
}

fn window_document_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = with_state_mut(|s| {
        let root = s.page.document_root();
        s.wrap_node(vm, root)
    });
    Ok(value)
}

fn window_inner_width_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (w, _) = viewport_size();
    Ok(Value::from_number(w))
}

fn window_inner_height_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, h) = viewport_size();
    Ok(Value::from_number(h))
}

fn window_device_pixel_ratio_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_i32(1))
}

fn window_scroll_x_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(with_state(|s| s.scroll_x)))
}

fn window_scroll_y_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(with_state(|s| s.scroll_y)))
}

fn window_origin_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let origin = with_state(|s| s.url.origin().ascii_serialization());
    Ok(str_value(vm, &origin))
}

fn window_name_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = get_global_prop(vm, host, "__ks_window_name")?;
    if value.is_undefined() {
        Ok(str_value(vm, ""))
    } else {
        Ok(value)
    }
}

fn window_name_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = arg_string(vm, host, args, 0)?;
    let value = str_value(vm, &text);
    let global = global_object_id(vm);
    let atom = vm.intern("__ks_window_name");
    let _ = set_property(vm, host, Value::from_object(global), atom, value, false);
    Ok(Value::UNDEFINED)
}

fn window_closed_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::FALSE)
}

fn window_null_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::NULL)
}

fn window_zero_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_i32(0))
}

fn window_event_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(with_state(|s| s.events.current_event))
}

fn apply_window_scroll(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    relative: bool,
) -> Result<Value, JsError> {
    let (mut x, mut y) = with_state(|s| (s.scroll_x, s.scroll_y));
    let first = arg(args, 0);
    if first.is_object() {
        if let Ok(left) = get_prop_named(vm, host, first, "left")
            && !left.is_undefined()
        {
            let n = value_to_number(vm, host, left).unwrap_or(0.0);
            x = if relative { x + n } else { n };
        }
        if let Ok(top) = get_prop_named(vm, host, first, "top")
            && !top.is_undefined()
        {
            let n = value_to_number(vm, host, top).unwrap_or(0.0);
            y = if relative { y + n } else { n };
        }
    } else {
        let nx = value_to_number(vm, host, first).unwrap_or(f64::NAN);
        let ny = value_to_number(vm, host, arg(args, 1)).unwrap_or(f64::NAN);
        if nx.is_finite() {
            x = if relative { x + nx } else { nx };
        }
        if ny.is_finite() {
            y = if relative { y + ny } else { ny };
        }
    }
    with_state_mut(|s| {
        s.scroll_x = x.max(0.0);
        s.scroll_y = y.max(0.0);
    });
    Ok(Value::UNDEFINED)
}

fn window_scroll_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    apply_window_scroll(vm, host, args, false)
}

fn window_scroll_by(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    apply_window_scroll(vm, host, args, true)
}

fn window_add_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event_type = arg_string(vm, host, args, 0)?;
    let callback = arg(args, 1);
    if callback.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    let options = arg(args, 2);
    let (capture, once, passive) = if options.is_object() {
        (
            get_prop_bool(vm, host, options, "capture"),
            get_prop_bool(vm, host, options, "once"),
            get_prop_bool(vm, host, options, "passive"),
        )
    } else {
        (to_bool(vm, options), false, false)
    };
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events.add_listener(
            TargetKey::Window,
            atom,
            &event_type,
            callback,
            capture,
            once,
            passive,
        );
    });
    Ok(Value::UNDEFINED)
}

fn window_remove_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event_type = arg_string(vm, host, args, 0)?;
    let callback = arg(args, 1);
    let options = arg(args, 2);
    let capture = if options.is_object() {
        get_prop_bool(vm, host, options, "capture")
    } else {
        to_bool(vm, options)
    };
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events
            .remove_listener(TargetKey::Window, atom, callback, capture);
    });
    Ok(Value::UNDEFINED)
}

fn window_dispatch_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = if this.is_object() {
        this
    } else {
        global_object_value(vm)
    };
    dispatch_event_override(vm, host, target, args)
}

fn window_report_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let error = arg(args, 0);
    let message = value_to_string(vm, host, error).unwrap_or_default();
    with_state_mut(|s| s.errors.push(message.clone()));
    let event = create_event_obj(vm, host, "ErrorEvent", "error", false, true);
    if event.is_object() {
        let message_val = str_value(vm, &message);
        let _ = set_prop_named(vm, host, event, "message", message_val);
        let _ = set_prop_named(vm, host, event, "error", error);
        let _ = dispatch_window_event_value(vm, host, event);
    }
    Ok(Value::UNDEFINED)
}

fn window_post_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = arg(args, 0);
    let origin = with_state(|s| s.url.origin().ascii_serialization());
    let origin_val = str_value(vm, &origin);
    let deliver = registry_get(vm, host, "windowDeliver")?;
    let _ = timer_schedule(vm, 0.0, None, deliver, vec![data, origin_val], false);
    Ok(Value::UNDEFINED)
}

fn window_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn window_get_selection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(get_selection(vm, host))
}

fn window_confirm(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::FALSE)
}

fn window_prompt(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::NULL)
}

fn window_open(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let url = if arg(args, 0).is_undefined() {
        String::new()
    } else {
        arg_string(vm, host, args, 0)?
    };
    if with_state(|s| s.resolve_url(&url)).is_none() {
        return Err(throw_dom_exception(vm, host, "SyntaxError", "Invalid URL"));
    }
    Ok(Value::NULL)
}

macro_rules! window_on_handler_pair {
    ($get:ident, $set:ident, $event:literal) => {
        fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            Ok(with_state(|s| {
                s.events.get_inline_handler(TargetKey::Window, atom)
            }))
        }
        fn $set(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            let handler = arg(args, 0);
            with_state_mut(|s| {
                s.events
                    .set_inline_handler(TargetKey::Window, atom, handler)
            });
            Ok(Value::UNDEFINED)
        }
    };
}

window_on_handler_pair!(win_onload_get, win_onload_set, "load");
window_on_handler_pair!(win_onerror_get, win_onerror_set, "error");
window_on_handler_pair!(win_onhashchange_get, win_onhashchange_set, "hashchange");
window_on_handler_pair!(win_onpopstate_get, win_onpopstate_set, "popstate");
window_on_handler_pair!(win_onmessage_get, win_onmessage_set, "message");
window_on_handler_pair!(
    win_onmessageerror_get,
    win_onmessageerror_set,
    "messageerror"
);
window_on_handler_pair!(win_onresize_get, win_onresize_set, "resize");
window_on_handler_pair!(win_onscroll_get, win_onscroll_set, "scroll");
window_on_handler_pair!(
    win_onbeforeunload_get,
    win_onbeforeunload_set,
    "beforeunload"
);
window_on_handler_pair!(win_onunload_get, win_onunload_set, "unload");
window_on_handler_pair!(win_onpageshow_get, win_onpageshow_set, "pageshow");
window_on_handler_pair!(win_onpagehide_get, win_onpagehide_set, "pagehide");
window_on_handler_pair!(win_onfocus_get, win_onfocus_set, "focus");
window_on_handler_pair!(win_onblur_get, win_onblur_set, "blur");
window_on_handler_pair!(win_onstorage_get, win_onstorage_set, "storage");
window_on_handler_pair!(win_ononline_get, win_ononline_set, "online");
window_on_handler_pair!(win_onoffline_get, win_onoffline_set, "offline");
window_on_handler_pair!(
    win_onrejectionhandled_get,
    win_onrejectionhandled_set,
    "rejectionhandled"
);
window_on_handler_pair!(
    win_onunhandledrejection_get,
    win_onunhandledrejection_set,
    "unhandledrejection"
);

fn install_window(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let global = global_object_id(vm);
    with_state_mut(|s| s.window_obj = Some(global));
    let global_val = Value::from_object(global);
    for name in ["window", "self", "top", "parent", "frames"] {
        install_data(vm, host, global, name, global_val, true, true, true);
    }
    for (name, get, set) in [
        (
            "onload",
            win_onload_get as NativeFnPtr,
            win_onload_set as NativeFnPtr,
        ),
        ("onerror", win_onerror_get, win_onerror_set),
        ("onhashchange", win_onhashchange_get, win_onhashchange_set),
        ("onpopstate", win_onpopstate_get, win_onpopstate_set),
        ("onmessage", win_onmessage_get, win_onmessage_set),
        (
            "onmessageerror",
            win_onmessageerror_get,
            win_onmessageerror_set,
        ),
        ("onresize", win_onresize_get, win_onresize_set),
        ("onscroll", win_onscroll_get, win_onscroll_set),
        (
            "onbeforeunload",
            win_onbeforeunload_get,
            win_onbeforeunload_set,
        ),
        ("onunload", win_onunload_get, win_onunload_set),
        ("onpageshow", win_onpageshow_get, win_onpageshow_set),
        ("onpagehide", win_onpagehide_get, win_onpagehide_set),
        ("onfocus", win_onfocus_get, win_onfocus_set),
        ("onblur", win_onblur_get, win_onblur_set),
        ("onstorage", win_onstorage_get, win_onstorage_set),
        ("ononline", win_ononline_get, win_ononline_set),
        ("onoffline", win_onoffline_get, win_onoffline_set),
        (
            "onrejectionhandled",
            win_onrejectionhandled_get,
            win_onrejectionhandled_set,
        ),
        (
            "onunhandledrejection",
            win_onunhandledrejection_get,
            win_onunhandledrejection_set,
        ),
    ] {
        install_accessor(vm, host, global, name, Some(get), Some(set));
    }
    install_accessor(
        vm,
        host,
        global,
        "document",
        Some(window_document_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "innerWidth",
        Some(window_inner_width_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "outerWidth",
        Some(window_inner_width_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "innerHeight",
        Some(window_inner_height_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "outerHeight",
        Some(window_inner_height_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "devicePixelRatio",
        Some(window_device_pixel_ratio_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "scrollX",
        Some(window_scroll_x_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "scrollY",
        Some(window_scroll_y_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "pageXOffset",
        Some(window_scroll_x_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "pageYOffset",
        Some(window_scroll_y_getter),
        None,
    );
    install_accessor(vm, host, global, "origin", Some(window_origin_getter), None);
    install_accessor(
        vm,
        host,
        global,
        "name",
        Some(window_name_getter),
        Some(window_name_setter),
    );
    install_accessor(vm, host, global, "closed", Some(window_closed_getter), None);
    install_accessor(vm, host, global, "opener", Some(window_null_getter), None);
    install_accessor(
        vm,
        host,
        global,
        "frameElement",
        Some(window_null_getter),
        None,
    );
    install_accessor(vm, host, global, "length", Some(window_zero_getter), None);
    install_accessor(vm, host, global, "event", Some(window_event_getter), None);
    install_method(vm, host, global, "scroll", window_scroll_to);
    install_method(vm, host, global, "scrollTo", window_scroll_to);
    install_method(vm, host, global, "scrollBy", window_scroll_by);

    let existing_add = get_global_prop(vm, host, "addEventListener").unwrap_or(Value::UNDEFINED);
    if !is_callable(vm, existing_add) {
        install_method(
            vm,
            host,
            global,
            "addEventListener",
            window_add_event_listener,
        );
    }
    let existing_remove =
        get_global_prop(vm, host, "removeEventListener").unwrap_or(Value::UNDEFINED);
    if !is_callable(vm, existing_remove) {
        install_method(
            vm,
            host,
            global,
            "removeEventListener",
            window_remove_event_listener,
        );
    }
    let existing_dispatch = get_global_prop(vm, host, "dispatchEvent").unwrap_or(Value::UNDEFINED);
    if !is_callable(vm, existing_dispatch) {
        install_method(vm, host, global, "dispatchEvent", window_dispatch_event);
    }

    install_method(vm, host, global, "reportError", window_report_error);
    install_method(vm, host, global, "postMessage", window_post_message);
    install_method(vm, host, global, "alert", window_noop);
    install_method(vm, host, global, "confirm", window_confirm);
    install_method(vm, host, global, "prompt", window_prompt);
    install_method(vm, host, global, "focus", window_noop);
    install_method(vm, host, global, "blur", window_noop);
    install_method(vm, host, global, "print", window_noop);
    install_method(vm, host, global, "stop", window_noop);
    install_method(vm, host, global, "close", window_noop);
    install_method(vm, host, global, "open", window_open);
    install_method(vm, host, global, "getSelection", window_get_selection);

    install_method(vm, host, global, "setTimeout", set_timeout);
    install_method(vm, host, global, "clearTimeout", clear_timer);
    install_method(vm, host, global, "setInterval", set_interval);
    install_method(vm, host, global, "clearInterval", clear_timer);
    install_method(
        vm,
        host,
        global,
        "requestAnimationFrame",
        request_animation_frame,
    );
    install_method(
        vm,
        host,
        global,
        "cancelAnimationFrame",
        cancel_animation_frame,
    );
    install_method(
        vm,
        host,
        global,
        "requestIdleCallback",
        request_idle_callback,
    );
    install_method(vm, host, global, "cancelIdleCallback", cancel_idle_callback);
    install_method(vm, host, global, "setImmediate", set_immediate);
    install_method(vm, host, global, "clearImmediate", clear_timer);
    let existing_microtask =
        get_global_prop(vm, host, "queueMicrotask").unwrap_or(Value::UNDEFINED);
    if !is_callable(vm, existing_microtask) {
        install_method(vm, host, global, "queueMicrotask", queue_microtask_native);
    }
    install_method(vm, host, global, "btoa", btoa_native);
    install_method(vm, host, global, "atob", atob_native);
    install_method(vm, host, global, "structuredClone", structured_clone_native);
}

fn install_network(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    install_headers(vm, host);
    install_request(vm, host);
    install_response(vm, host);
    install_xhr(vm, host);
    install_form_data(vm, host);
    install_blob(vm, host);
    install_file_reader(vm, host);
    let global = global_object_id(vm);
    install_method(vm, host, global, "fetch", fetch_native);
}

/// Installs all Window / Web Platform APIs onto Wind's global object.
pub fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let _ = setup_iterator_proto(vm, host);
    let deadline_proto = make_proto(vm, None);
    install_method(
        vm,
        host,
        deadline_proto,
        "timeRemaining",
        idle_deadline_time_remaining,
    );
    let _ = registry_set(
        vm,
        host,
        "deadlineProto",
        Value::from_object(deadline_proto),
    );

    install_events(vm, host);
    install_url(vm, host);
    install_url_search_params(vm, host);
    install_location(vm, host);
    install_history(vm, host);
    install_storage(vm, host);
    install_match_media(vm, host);
    install_range(vm, host);
    install_selection(vm, host);
    install_tree_walker(vm, host);
    install_dom_parser(vm, host);
    install_xml_serializer(vm, host);
    install_dom_exception(vm, host);
    install_abort(vm, host);
    install_message_channel(vm, host);
    install_broadcast_channel(vm, host);
    install_performance(vm, host);
    install_crypto(vm, host);
    install_console_override(vm, host);
    install_custom_elements(vm, host);
    install_text_codecs(vm, host);
    install_navigator(vm, host);
    install_screen(vm, host);
    install_network(vm, host);
    install_window(vm, host);
}
