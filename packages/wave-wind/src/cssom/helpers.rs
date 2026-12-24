// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared CSSOM allocation, prototype dispatch, hidden-property, promise and registry helpers.

use std::cell::RefCell;
use std::rc::Rc;

use wave_dom::NodeId;
use wind::HostHandle;
use wind::atom::Atom;
use wind::error::{ErrorKind, JsError};
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, StringId, Value};
use wind::vm::{NativeFnPtr, Vm};

use crate::state::{
    HostObjData, WaveWindHost, WaveWindState, install_data, make_js_array, type_error, with_state,
};
use crate::strings::{intern_js_str, with_js_str};

use super::inline_style::decl_id_name;

/// Core computed-style longhands exposed through `length`, `item()` and computed `cssText`.
pub(super) const COMPUTED_CORE_PROPS: &[&str] = &[
    "display",
    "position",
    "visibility",
    "opacity",
    "color",
    "background-color",
    "font-size",
    "font-weight",
    "font-family",
    "line-height",
    "width",
    "height",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "overflow-x",
    "overflow-y",
    "z-index",
    "box-sizing",
    "flex-direction",
    "text-align",
    "white-space",
    "pointer-events",
    "cursor",
    "transform",
    "float",
    "clear",
    "direction",
    "top",
    "right",
    "bottom",
    "left",
];

pub(super) const REL_TOKENS: &[&str] = &[
    "alternate",
    "author",
    "canonical",
    "dns-prefetch",
    "help",
    "icon",
    "license",
    "manifest",
    "modulepreload",
    "next",
    "pingback",
    "preconnect",
    "prefetch",
    "preload",
    "prerender",
    "prev",
    "search",
    "stylesheet",
];

// ---------------------------------------------------------------------------
// Allocation and prototype dispatch helpers
// ---------------------------------------------------------------------------

pub(super) fn alloc_host_obj(vm: &mut Vm, h: HostHandle, proto: Option<ObjectId>) -> ObjectId {
    let value = vm.alloc_host_object(h, false);
    let id = value.as_object().expect("host object is an object");
    let mut header = vm.heap.header(id);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.set_header(id, &header);
    id
}

pub(super) fn alloc_ordinary(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.alloc_object(SlabClass::Class0, header)
}

pub(super) fn alloc_plain(vm: &mut Vm) -> ObjectId {
    let proto = vm.intrinsics.object_proto;
    alloc_ordinary(vm, proto)
}

pub(super) fn host_handle_of(vm: &Vm, value: Value) -> Option<HostHandle> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    (header.kind == ObjectKind::Host).then(|| header.host_handle())
}

pub(super) fn temp_host(state: &Rc<RefCell<WaveWindState>>) -> WaveWindHost {
    WaveWindHost::new(Rc::clone(state))
}

pub(super) fn atom_key_value(vm: &mut Vm, key: Atom) -> Value {
    if let Some(symbol) = key.symbol_id() {
        return Value::from_symbol(symbol);
    }
    let key_text = vm.atoms.resolve(key).unwrap_or("").to_owned();
    intern_js_str(vm, &key_text)
}

/// Walks a prototype chain looking for `key`, invoking accessors with `recv` as `this`.
/// Returns `Ok(None)` when no prototype in the chain owns the property.
pub(super) fn get_proto_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Option<ObjectId>,
    recv: Value,
    key: Atom,
) -> Result<Option<Value>, JsError> {
    let key_value = atom_key_value(vm, key);
    let mut current = proto;
    while let Some(id) = current {
        if let Some(desc) =
            wind::vm::get_own_property_desc(vm, host, Value::from_object(id), key_value)?
        {
            if let Some(value) = desc.value {
                return Ok(Some(value));
            }
            if let Some(getter) = desc.get
                && wind::vm::is_callable(vm, getter)
            {
                return Ok(Some(vm.call_value(getter, recv, &[], host)?));
            }
            return Ok(Some(Value::UNDEFINED));
        }
        current = vm.heap.proto_of(id);
    }
    Ok(None)
}

/// Walks a prototype chain looking for an accessor setter for `key`. Returns `Ok(true)` when an
/// accessor was found (the write is either handled or ignored) and `Ok(false)` for data
/// properties or missing keys, so the caller can apply its dynamic-property behavior.
pub(super) fn set_proto_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Option<ObjectId>,
    recv: Value,
    key: Atom,
    value: Value,
) -> Result<bool, JsError> {
    let key_value = atom_key_value(vm, key);
    let mut current = proto;
    while let Some(id) = current {
        if let Some(desc) =
            wind::vm::get_own_property_desc(vm, host, Value::from_object(id), key_value)?
        {
            if desc.is_accessor() {
                if let Some(setter) = desc.set
                    && wind::vm::is_callable(vm, setter)
                {
                    let _ = vm.call_value(setter, recv, &[value], host)?;
                }
                return Ok(true);
            }
            return Ok(false);
        }
        current = vm.heap.proto_of(id);
    }
    Ok(false)
}

pub(super) fn is_truthy(value: Value) -> bool {
    if value.is_nullish() {
        return false;
    }
    if let Some(b) = value.as_bool() {
        return b;
    }
    if let Some(n) = value.as_f64() {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(sid) = value.as_string() {
        return sid != StringId::EMPTY;
    }
    true
}

pub(super) fn arg_str(vm: &Vm, args: &[Value], index: usize) -> String {
    let value = args.get(index).copied().unwrap_or(Value::UNDEFINED);
    with_js_str(vm, value, |s| s.to_owned())
}

pub(super) fn arg_i32(vm: &Vm, args: &[Value], index: usize, default: i32) -> i32 {
    let Some(value) = args.get(index).copied() else {
        return default;
    };
    if value.is_undefined() {
        return default;
    }
    if let Some(n) = value.as_i32() {
        return n;
    }
    if let Some(n) = value.as_f64() {
        return n as i32;
    }
    let text = with_js_str(vm, value, |s| s.to_owned());
    text.trim().parse::<i32>().unwrap_or(default)
}

// ---------------------------------------------------------------------------
// JS object, symbol, hidden-property and DOMException helpers
// ---------------------------------------------------------------------------

pub(super) fn get_prop_named(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.intern(name);
    wind::vm::get_property(vm, host, value, atom)
}

pub(super) fn global_object_value(vm: &Vm) -> Option<Value> {
    vm.global_object.map(Value::from_object)
}

pub(super) fn global_ctor_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
) -> Option<ObjectId> {
    let global = global_object_value(vm)?;
    let ctor = get_prop_named(vm, host, global, ctor_name).ok()?;
    if !ctor.is_object() {
        return None;
    }
    let proto = get_prop_named(vm, host, ctor, "prototype").ok()?;
    proto.as_object()
}

pub(super) fn global_symbol(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    symbol_name: &str,
) -> Option<Value> {
    let global = global_object_value(vm)?;
    let ctor = get_prop_named(vm, host, global, "Symbol").ok()?;
    if !ctor.is_object() {
        return None;
    }
    let value = get_prop_named(vm, host, ctor, symbol_name).ok()?;
    if value.is_undefined() {
        None
    } else {
        Some(value)
    }
}

pub(super) fn install_symbol_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    symbol_name: &str,
    value: Value,
    writable: bool,
) {
    let Some(symbol) = global_symbol(vm, host, symbol_name) else {
        return;
    };
    let desc = PropDesc::data(value, writable, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), symbol, &desc);
}

pub(super) fn install_symbol_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    symbol_name: &str,
    func: NativeFnPtr,
) {
    let Some(symbol) = global_symbol(vm, host, symbol_name) else {
        return;
    };
    let atom = vm.intern(&format!("[Symbol.{symbol_name}]"));
    let function = vm.register_native(atom, func);
    let desc = PropDesc::data(function, true, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), symbol, &desc);
}

pub(super) fn get_symbol_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    symbol_name: &str,
) -> Option<Value> {
    let symbol = global_symbol(vm, host, symbol_name)?;
    let desc =
        wind::vm::get_own_property_desc(vm, host, Value::from_object(target), symbol).ok()??;
    desc.value
}

pub(super) fn install_hidden(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
) {
    install_data(vm, host, target, name, value, true, false, true);
}

pub(super) fn get_hidden_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
) -> Value {
    get_prop_named(vm, host, Value::from_object(target), name).unwrap_or(Value::UNDEFINED)
}

pub(super) fn hidden_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
) -> String {
    let value = get_hidden_value(vm, host, target, name);
    if value.is_string() {
        with_js_str(vm, value, |s| s.to_owned())
    } else {
        String::new()
    }
}

pub(super) fn resolved_promise(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    let Some(global) = global_object_value(vm) else {
        return Ok(Value::UNDEFINED);
    };
    let ctor = get_prop_named(vm, host, global, "Promise")?;
    if !wind::vm::is_callable(vm, ctor) {
        return Ok(Value::UNDEFINED);
    }
    let resolve = get_prop_named(vm, host, ctor, "resolve")?;
    if !wind::vm::is_callable(vm, resolve) {
        return Ok(Value::UNDEFINED);
    }
    vm.call_value(resolve, ctor, &[value], host)
}

pub(super) fn rejected_promise(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    reason: Value,
) -> Result<Value, JsError> {
    let Some(global) = global_object_value(vm) else {
        return Ok(Value::UNDEFINED);
    };
    let ctor = get_prop_named(vm, host, global, "Promise")?;
    if !wind::vm::is_callable(vm, ctor) {
        return Ok(Value::UNDEFINED);
    }
    let reject = get_prop_named(vm, host, ctor, "reject")?;
    if !wind::vm::is_callable(vm, reject) {
        return Ok(Value::UNDEFINED);
    }
    vm.call_value(reject, ctor, &[reason], host)
}

pub(super) fn array_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: &[Value],
    method: &str,
) -> Result<Value, JsError> {
    let array = make_js_array(vm, host, items, None);
    let Some(array_id) = array.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let func = get_prop_named(vm, host, Value::from_object(array_id), method)?;
    if !wind::vm::is_callable(vm, func) {
        return Ok(Value::UNDEFINED);
    }
    vm.call_value(func, array, &[], host)
}

pub(super) fn dom_exception_code(name: &str) -> i32 {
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

pub(super) fn make_dom_exception(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    message: &str,
) -> Value {
    let proto = global_ctor_proto(vm, host, "DOMException")
        .or(vm.intrinsics.error_proto)
        .or(vm.intrinsics.object_proto);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto;
    let base = vm.enter_roots();
    let id = vm.heap.alloc_object(SlabClass::Class0, header);
    let value = Value::from_object(id);
    vm.root_temp(value);
    let message_val = intern_js_str(vm, message);
    install_data(vm, host, id, "message", message_val, true, false, true);
    let name_val = intern_js_str(vm, name);
    install_data(vm, host, id, "name", name_val, true, false, true);
    install_data(
        vm,
        host,
        id,
        "code",
        Value::from_i32(dom_exception_code(name)),
        true,
        false,
        true,
    );
    vm.exit_roots(base);
    value
}

pub(super) fn throw_dom_exception(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    message: &str,
) -> JsError {
    let value = make_dom_exception(vm, host, name, message);
    let error = JsError::new(ErrorKind::Error, name);
    vm.record_thrown_value(error.clone(), value);
    error
}

pub(super) fn cssom_registry(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Option<ObjectId> {
    let global = global_object_value(vm)?;
    if let Ok(value) = get_prop_named(vm, host, global, "__ks_cssom_registry")
        && let Some(id) = value.as_object()
    {
        return Some(id);
    }
    let reg = alloc_plain(vm);
    let global_id = global.as_object()?;
    install_data(
        vm,
        host,
        global_id,
        "__ks_cssom_registry",
        Value::from_object(reg),
        true,
        false,
        true,
    );
    Some(reg)
}

pub(super) fn registry_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: &str) -> Option<Value> {
    let reg = cssom_registry(vm, host)?;
    let value = get_prop_named(vm, host, Value::from_object(reg), key).ok()?;
    if value.is_undefined() {
        None
    } else {
        Some(value)
    }
}

pub(super) fn registry_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: &str, value: Value) {
    if let Some(reg) = cssom_registry(vm, host) {
        install_data(vm, host, reg, key, value, true, false, true);
    }
}
pub(super) fn token_target(vm: &Vm, this: Value) -> Result<(NodeId, &'static str), JsError> {
    let h = host_handle_of(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::TokenList { node, attr }) => Some((*node, *attr)),
        _ => None,
    })
    .ok_or_else(|| type_error("Illegal invocation"))
}

pub(super) fn style_target(vm: &Vm, this: Value) -> Result<(NodeId, bool), JsError> {
    let h = host_handle_of(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::CssStyleDecl { node, computed }) => Some((*node, *computed)),
        _ => None,
    })
    .ok_or_else(|| type_error("Illegal invocation"))
}

pub(super) fn sheet_handle(vm: &Vm, this: Value) -> Result<HostHandle, JsError> {
    let h = host_handle_of(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    let ok = with_state(|s| matches!(s.host_objs.get(h), Some(HostObjData::StyleSheet { .. })));
    if ok {
        Ok(h)
    } else {
        Err(type_error("Illegal invocation"))
    }
}

pub(super) fn style_prop_at(
    state: &Rc<RefCell<WaveWindState>>,
    node: NodeId,
    computed: bool,
    index: u32,
) -> Option<String> {
    if computed {
        return COMPUTED_CORE_PROPS
            .get(index as usize)
            .map(|prop| (*prop).to_owned());
    }
    let mut s = state.borrow_mut();
    s.page
        .doc
        .read_inline_style(node, |block| {
            block
                .declarations()
                .get(index as usize)
                .map(|declaration| decl_id_name(declaration.id()))
        })
        .flatten()
}
