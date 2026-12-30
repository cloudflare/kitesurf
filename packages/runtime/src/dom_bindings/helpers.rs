// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared value, node, attribute and prototype helpers for the DOM bindings.

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{NodeId, NodeKind};
use wind::error::{ErrorKind, JsError};
use wind::heap::{ElementsKind, ObjHeader, ObjectKind, SlabClass};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, ShapeId, Value};
use wind::vm::{MagicNativeFnPtr, NativeFnPtr, Vm};
use crate::state::{WaveWindState, install_data, make_proto, type_error, with_state, with_state_mut};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveElement, WaveNode};

use super::collections::bump_dom_epoch;

pub(super) fn ext_class_list(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, node: NodeId) -> Value {
    crate::cssom::get_or_create_class_list(vm, node)
}

pub(super) fn ext_style_decl(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, node: NodeId) -> Value {
    crate::cssom::get_or_create_style_decl(vm, node)
}

pub(super) fn ext_dataset(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, node: NodeId) -> Value {
    crate::cssom::get_or_create_dataset(vm, node)
}

pub(super) fn ext_rel_list(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, node: NodeId) -> Value {
    crate::cssom::create_rel_list(vm, node)
}

pub(super) fn ext_notify_child_list(
    target: NodeId,
    added: &[NodeId],
    removed: &[NodeId],
    prev_sibling: Option<NodeId>,
    next_sibling: Option<NodeId>,
) {
    crate::observers::notify_child_list(target, added, removed, prev_sibling, next_sibling);
}

pub(super) fn ext_notify_attribute(target: NodeId, name: &str, old_value: Option<String>) {
    crate::observers::notify_attribute(target, name, old_value);
}

pub(super) fn ext_notify_character_data(target: NodeId, old_value: Option<String>) {
    crate::observers::notify_character_data(target, old_value);
}

// ---------------------------------------------------------------------------
// Small value / node helpers
// ---------------------------------------------------------------------------

#[inline]
pub(super) fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

#[inline]
pub(super) fn arg_opt(args: &[Value], index: usize) -> Option<Value> {
    args.get(index).copied()
}

fn object_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<String>, JsError> {
    let atom = vm.intern("String");
    let Some(binding) = vm.global_binding(atom) else {
        return Ok(None);
    };
    let ctor = binding.value;
    if !wind::vm::is_callable(vm, ctor) {
        return Ok(None);
    }
    let result = vm.call_value(ctor, Value::UNDEFINED, &[value], host)?;
    let Some(sid) = result.as_string() else {
        return Ok(None);
    };
    if let Some(s) = vm.heap.string_ascii(sid) {
        return Ok(Some(s.to_owned()));
    }
    Ok(Some(vm.heap.string_lossy(sid).unwrap_or_default()))
}

/// WebIDL `DOMString` conversion: ECMAScript `ToString` with the right number formatting
/// (`Infinity`, `NaN`, `-0`) and `ToPrimitive` order (`toString` then `valueOf`).
pub(super) fn try_str_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<String, JsError> {
    if let Some(sid) = value.as_string() {
        if let Some(s) = vm.heap.string_ascii(sid) {
            return Ok(s.to_owned());
        }
        return Ok(vm.heap.string_lossy(sid).unwrap_or_default());
    }
    if let Some(i) = value.as_i32() {
        return Ok(i.to_string());
    }
    if let Some(n) = value.as_f64() {
        return Ok(wind::builtins::number_ops::number_to_string(n, 10));
    }
    if value.is_undefined() {
        return Ok("undefined".to_owned());
    }
    if value.is_null() {
        return Ok("null".to_owned());
    }
    if value == Value::TRUE {
        return Ok("true".to_owned());
    }
    if value == Value::FALSE {
        return Ok("false".to_owned());
    }
    if value.is_symbol() {
        return Err(type_error("Cannot convert a Symbol value to a string"));
    }
    if (value.is_object() || value.is_bigint())
        && let Some(text) = object_to_string(vm, host, value)?
    {
        return Ok(text);
    }
    Ok(with_js_str(vm, value, |s| s.to_owned()))
}

/// Converts a JS value to a Rust `String` using the zero-copy bridge fast path.
pub(super) fn str_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> String {
    match try_str_of(vm, host, value) {
        Ok(s) => s,
        Err(_) => with_js_str(vm, value, |s| s.to_owned()),
    }
}

pub(super) fn arg_str(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> String {
    str_of(vm, host, arg(args, index))
}

pub(super) fn opt_str(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Option<String> {
    let v = arg_opt(args, index)?;
    if v.is_nullish() {
        return None;
    }
    Some(str_of(vm, host, v))
}

pub(super) fn primitive_number(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Value {
    if !value.is_object() {
        return value;
    }
    for method in ["valueOf", "toString"] {
        let atom = vm.intern(method);
        if let Ok(func) = wind::vm::get_property(vm, host, value, atom)
            && wind::vm::is_callable(vm, func)
            && let Ok(result) = vm.call_value(func, value, &[], host)
            && !result.is_object()
        {
            return result;
        }
    }
    Value::UNDEFINED
}

pub(super) fn f64_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> f64 {
    if let Some(n) = value.as_f64() {
        return n;
    }
    if let Some(b) = value.as_bool() {
        return if b { 1.0 } else { 0.0 };
    }
    if value.is_null() {
        return 0.0;
    }
    if value.is_undefined() {
        return f64::NAN;
    }
    if value.is_string() {
        let text = with_js_str(vm, value, |s| s.to_owned());
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return 0.0;
        }
        if let Ok(n) = trimmed.parse::<f64>() {
            return n;
        }
        let stripped = trimmed.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
        if let Ok(n) = stripped.parse::<f64>() {
            return n;
        }
        return f64::NAN;
    }
    if value.is_object() {
        let prim = primitive_number(vm, host, value);
        return f64_of(vm, host, prim);
    }
    f64::NAN
}

pub(super) fn arg_f64(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> f64 {
    f64_of(vm, host, arg(args, index))
}

pub(super) fn f64_to_i32(n: f64) -> i32 {
    if n.is_nan() || n.is_infinite() {
        return 0;
    }
    n.trunc().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

pub(super) fn f64_to_u32(n: f64) -> u32 {
    if n.is_nan() || n <= 0.0 {
        return 0;
    }
    if n >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    n.trunc() as u32
}

pub(super) fn arg_i32(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> i32 {
    f64_to_i32(arg_f64(vm, host, args, index))
}

pub(super) fn arg_u32(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> u32 {
    f64_to_u32(arg_f64(vm, host, args, index))
}

/// WebIDL `unsigned long` conversion (ToUint32, modulo 2^32).
pub(super) fn to_webidl_u32(n: f64) -> u32 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return 0;
    }
    n.trunc().rem_euclid(4294967296.0) as u32
}

pub(super) fn arg_webidl_u32(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> u32 {
    to_webidl_u32(arg_f64(vm, host, args, index))
}

pub(super) fn bool_of(vm: &Vm, value: Value) -> bool {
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
    !value.is_undefined()
}

pub(super) fn arg_bool(vm: &Vm, args: &[Value], index: usize) -> bool {
    bool_of(vm, arg(args, index))
}

pub(super) fn get_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.intern(name);
    wind::vm::get_property(vm, host, obj, atom)
}

pub(super) fn set_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
    value: Value,
) -> Result<(), JsError> {
    let atom = vm.intern(name);
    let _ = wind::vm::set_property(vm, host, obj, atom, value, false)?;
    Ok(())
}

pub(super) fn get_prop_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> bool {
    get_prop(vm, host, obj, name)
        .map(|v| bool_of(vm, v))
        .unwrap_or(false)
}

pub(super) fn get_prop_str(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> String {
    match get_prop(vm, host, obj, name) {
        Ok(v) if !v.is_undefined() => str_of(vm, host, v),
        _ => String::new(),
    }
}

/// Stores an internal non-enumerable property on a JS object (used for per-reflector state).
pub(super) fn set_internal(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
    value: Value,
) {
    let key = intern_js_str(vm, name);
    let desc = PropDesc::data(value, true, false, true);
    let _ = wind::vm::define_own_property(vm, host, obj, key, &desc);
}

pub(super) fn get_internal(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Option<Value> {
    get_prop(vm, host, obj, name)
        .ok()
        .filter(|v| !v.is_undefined())
}

pub(super) fn this_node(vm: &Vm, this: Value) -> Result<NodeId, JsError> {
    WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))
}

/// Stores a prototype id in Wind's GC-rooted hidden globals (thread-local ids go stale on GC).
pub(super) fn declare_hidden_proto(vm: &mut Vm, name: &str, proto: ObjectId) {
    let atom = vm.intern(name);
    vm.declare_global(atom, Value::from_object(proto), true);
}

pub(super) fn hidden_proto(vm: &mut Vm, name: &str) -> Option<ObjectId> {
    let atom = vm.intern(name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .and_then(|value| value.as_object())
}

pub(super) fn set_reflector_proto(vm: &mut Vm, val: Value, proto: Option<ObjectId>) {
    if let (Some(obj), Some(proto)) = (val.as_object(), proto) {
        let mut header = vm.heap.header(obj);
        if header.proto != Some(proto) {
            header.proto = Some(proto);
            vm.heap.set_header(obj, &header);
        }
    }
}

pub(super) fn wrap_node(vm: &mut Vm, node: NodeId) -> Value {
    if let Some(obj) = with_state(|s| s.reflectors.get(node)) {
        return Value::from_object(obj);
    }
    let val = with_state_mut(|s| s.wrap_node(vm, node));
    match node_kind(vm, node) {
        Some(NodeKind::ProcessingInstruction) => {
            let proto = hidden_proto(vm, "__ks_pi_proto");
            set_reflector_proto(vm, val, proto);
        }
        Some(NodeKind::Element) => {
            let ns = with_state(|s| s.page.namespace(node));
            let proto = match ns {
                Some(n) if n.is_html() || n.is_svg() => None,
                Some(NamespaceId::MathMl) => {
                    let mathml = hidden_proto(vm, "__ks_mathml_element_proto");
                    mathml.or_else(|| with_state(|s| s.protos.element))
                }
                _ => with_state(|s| s.protos.element),
            };
            set_reflector_proto(vm, val, proto);
        }
        _ => {}
    }
    val
}

pub(super) fn wrap_opt(vm: &mut Vm, node: Option<NodeId>) -> Value {
    match node {
        Some(n) => wrap_node(vm, n),
        None => Value::NULL,
    }
}

pub(super) fn node_kind(_vm: &Vm, node: NodeId) -> Option<NodeKind> {
    with_state(|s| s.page.doc.links(node).map(|l| l.kind))
}

pub(super) fn is_fragment(_vm: &Vm, node: NodeId) -> bool {
    with_state(|s| s.page.is_fragment(node))
}

pub(super) fn is_connected(_vm: &Vm, node: NodeId) -> bool {
    with_state(|s| s.page.is_connected(node))
}

pub(super) fn local_name_string(_vm: &Vm, node: NodeId) -> Option<String> {
    with_state(|s| s.page.local_name(node).map(|n| n.to_string()))
}

pub(super) fn is_html_element(_vm: &Vm, node: NodeId) -> bool {
    with_state(|s| s.page.namespace(node).is_some_and(|ns| ns.is_html()))
}

pub(super) fn element_tag(vm: &Vm, node: NodeId) -> String {
    local_name_string(vm, node).unwrap_or_default()
}

pub(super) fn attr_exists(_vm: &Vm, node: NodeId, name: &str) -> bool {
    let local = LocalName::from(name);
    with_state(|s| s.page.has_attribute(node, &local))
}

pub(super) fn attr_string(_vm: &Vm, node: NodeId, name: &str) -> Option<String> {
    let local = LocalName::from(name);
    with_state(|s| {
        s.page
            .get_attribute(node, &local)
            .map(|(_, v)| v.to_owned())
    })
}

pub(super) fn attr_reflect_get(vm: &mut Vm, node: NodeId, name: &str) -> Value {
    let local = LocalName::from(name);
    with_state_mut(|s| {
        if let Some((raw, text)) = s.page.get_attribute(node, &local) {
            s.strings.js_for_wave_interned(vm, raw, text)
        } else {
            s.strings.empty_str
        }
    })
}

struct ReactionHost;

impl HostHooks<Vm> for ReactionHost {
    fn queues_microtasks(&self) -> bool {
        false
    }
}

pub(super) fn set_attr_raw(vm: &mut Vm, node: NodeId, name: &str, value: &str) {
    let local = LocalName::from(name);
    let (old, changed) = with_state_mut(|s| {
        let old = s
            .page
            .get_attribute(node, &local)
            .map(|(_, v)| v.to_owned());
        if old.as_deref() == Some(value) && s.observers.mutation_observers.is_empty() {
            return (old, false);
        }
        s.page.set_attribute(node, local, value);
        (old, true)
    });
    if changed {
        bump_dom_epoch();
        ext_notify_attribute(node, name, old.clone());
    }
    let mut reaction_host = ReactionHost;
    crate::state::WaveWindState::notify_custom_element_attribute(
        vm,
        &mut reaction_host,
        node,
        name,
        old.as_deref(),
        Some(value),
        None,
    );
    super::mutation::sync_link_after_attr(vm, node, name);
}
pub(super) fn remove_attr_raw(vm: &mut Vm, node: NodeId, name: &str) {
    let local = LocalName::from(name);
    let (removed, old) = with_state_mut(|s| {
        let old = s
            .page
            .get_attribute(node, &local)
            .map(|(_, v)| v.to_owned());
        let removed = s.page.remove_attribute(node, &local);
        (removed, old)
    });
    if removed {
        bump_dom_epoch();
        ext_notify_attribute(node, name, old.clone());
        let mut reaction_host = ReactionHost;
        crate::state::WaveWindState::notify_custom_element_attribute(
            vm,
            &mut reaction_host,
            node,
            name,
            old.as_deref(),
            None,
            None,
        );
        super::mutation::sync_link_after_attr(vm, node, name);
    }
}

pub(super) fn set_bool_attr(vm: &mut Vm, node: NodeId, name: &str, on: bool) {
    if on {
        set_attr_raw(vm, node, name, "");
    } else {
        remove_attr_raw(vm, node, name);
    }
}

pub(super) fn attr_bool(vm: &Vm, node: NodeId, name: &str) -> bool {
    attr_exists(vm, node, name)
}

pub(super) fn node_list_value(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    nodes: Vec<NodeId>,
    collection: bool,
) -> Value {
    let proto = with_state(|s| {
        if collection {
            s.protos.html_collection
        } else {
            s.protos.node_list
        }
    });
    let items: Vec<Value> = nodes.into_iter().map(|n| wrap_node(vm, n)).collect();
    make_js_array_owned(vm, items, proto)
}

/// Packs an owned value vector into a dense JS Array without copying it again.
fn make_js_array_owned(vm: &mut Vm, items: Vec<Value>, proto: Option<ObjectId>) -> Value {
    let elems = vm.heap.alloc_elements(ElementsKind::PackedValues(items));
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.proto = proto.or(vm.intrinsics.array_proto);
    header.elements = Some(elems);
    header.shape = ShapeId::EMPTY;
    let arr_id = vm.heap.alloc_object(SlabClass::Class0, header);
    Value::from_object(arr_id)
}

pub(super) fn make_plain_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: &[(&str, Value)],
) -> Value {
    make_plain_object_with_proto(vm, host, None, entries)
}

pub(super) fn make_plain_object_with_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Option<ObjectId>,
    entries: &[(&str, Value)],
) -> Value {
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let obj = Value::from_object(id);
    for &(name, value) in entries {
        install_data(vm, host, id, name, value, true, true, true);
    }
    obj
}

pub(super) fn global_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
) -> Option<ObjectId> {
    let global = vm.global_object?;
    let ctor = get_prop(vm, host, Value::from_object(global), name).ok()?;
    if !ctor.is_object() {
        return None;
    }
    get_prop(vm, host, ctor, "prototype")
        .ok()
        .and_then(|v| v.as_object())
}

pub(super) fn global_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> Value {
    let Some(global) = vm.global_object else {
        return Value::UNDEFINED;
    };
    get_prop(vm, host, Value::from_object(global), name).unwrap_or(Value::UNDEFINED)
}

pub(super) fn set_object_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    proto: Value,
) {
    let object_atom = vm.intern("Object");
    let Some(binding) = vm.global_binding(object_atom) else {
        return;
    };
    let object_ctor = binding.value;
    if let Ok(setter) = get_prop(vm, host, object_ctor, "setPrototypeOf")
        && wind::vm::is_callable(vm, setter)
    {
        let _ = vm.call_value(setter, object_ctor, &[target, proto], host);
    }
}

pub(super) fn install_to_string_tag(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    tag: &str,
) {
    let symbol_atom = vm.intern("Symbol");
    let Some(binding) = vm.global_binding(symbol_atom) else {
        return;
    };
    let symbol_ctor = binding.value;
    if !symbol_ctor.is_object() {
        return;
    }
    let Ok(symbol) = get_prop(vm, host, symbol_ctor, "toStringTag") else {
        return;
    };
    let value = str_value(vm, tag);
    let desc = PropDesc::data(value, false, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), symbol, &desc);
}

/// Defines an accessor whose getter/setter are magic-tagged natives (table-driven reflections).
pub(super) fn install_magic_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    getter: Option<(MagicNativeFnPtr, u16)>,
    setter: Option<(MagicNativeFnPtr, u16)>,
) {
    let atom = vm.intern(name);
    let get = getter.map(|(f, m)| vm.register_magic_native(atom, f, m));
    let set = setter.map(|(f, m)| vm.register_magic_native(atom, f, m));
    let key = intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get,
        set,
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), key, &desc);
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

pub(super) fn make_dom_exception_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    message: &str,
) -> Value {
    let proto = with_state(|s| s.protos.dom_exception).or(vm.intrinsics.error_proto);
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto;
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let msg_val = str_value(vm, message);
    let name_val = str_value(vm, name);
    install_data(vm, host, id, "message", msg_val, true, false, true);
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
    Value::from_object(id)
}

pub(super) fn throw_dom_exception(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    message: &str,
) -> JsError {
    let value = make_dom_exception_value(vm, host, name, message);
    let error = JsError::new(ErrorKind::Error, format!("{name}: {message}"));
    vm.record_thrown_value(error.clone(), value);
    error
}

pub(super) fn str_value(vm: &mut Vm, text: &str) -> Value {
    intern_js_str(vm, text)
}

pub(super) fn node_children(_vm: &Vm, node: NodeId) -> Vec<NodeId> {
    with_state(|s| s.page.child_nodes(node))
}

pub(super) fn parent_of(_vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.parent_node(node))
}

pub(super) fn first_child_of(_vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.first_child(node))
}

pub(super) fn next_sibling_of(_vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.next_sibling(node))
}

pub(super) fn prev_sibling_of(_vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.prev_sibling(node))
}

pub(super) fn next_element_sibling_of(_vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.next_element_sibling(node))
}

pub(super) fn prev_element_sibling_of(_vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.prev_element_sibling(node))
}

pub(super) fn element_children_of(_vm: &Vm, node: NodeId) -> Vec<NodeId> {
    with_state(|s| s.page.element_children(node))
}

pub(super) fn resolved_promise(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Value {
    let Some(global_id) = vm.global_object else {
        return Value::UNDEFINED;
    };
    let global = Value::from_object(global_id);
    let atom = vm.intern("Promise");
    let Ok(ctor) = wind::vm::get_property(vm, host, global, atom) else {
        return Value::UNDEFINED;
    };
    if !wind::vm::is_callable(vm, ctor) {
        return Value::UNDEFINED;
    }
    let resolve_atom = vm.intern("resolve");
    let Ok(resolve) = wind::vm::get_property(vm, host, ctor, resolve_atom) else {
        return Value::UNDEFINED;
    };
    if !wind::vm::is_callable(vm, resolve) {
        return Value::UNDEFINED;
    }
    vm.call_value(resolve, ctor, &[value], host)
        .unwrap_or(Value::UNDEFINED)
}
pub(super) fn noop_method(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}
pub(super) fn resolve_url_attr(vm: &Vm, node: NodeId, attr: &str) -> String {
    let Some(raw) = attr_string(vm, node, attr) else {
        return String::new();
    };
    if raw.is_empty() {
        return String::new();
    }
    with_state(|s| s.resolve_url(&raw))
        .map(|u| u.to_string())
        .unwrap_or(raw)
}
pub(super) fn install_ctor_shared(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    proto: ObjectId,
    ctor_fn: NativeFnPtr,
) -> ObjectId {
    let atom = vm.intern(name);
    let ctor_val = vm.register_native(atom, ctor_fn);
    let ctor_id = ctor_val.as_object().expect("native fn is object");
    install_data(
        vm,
        host,
        ctor_id,
        "prototype",
        Value::from_object(proto),
        false,
        false,
        false,
    );
    if let Some(global) = vm.global_object {
        install_data(vm, host, global, name, ctor_val, true, false, true);
    }
    ctor_id
}
pub(super) fn child_proto(vm: &mut Vm, parent: ObjectId) -> ObjectId {
    make_proto(vm, Some(parent))
}

pub(super) fn ctor_illegal(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}
