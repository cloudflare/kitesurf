// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rust DOM prototype bindings installed directly on Wind.
//!
//! Every getter/setter/method here is a bare `NativeFnPtr` (no captures) that unwraps the
//! 32-byte `DomNode` reflector header in two instructions and talks straight to `WavePage`
//! through the typed `traits.rs` traits.

use std::cell::Cell;

use markup5ever::LocalName;
use url::Url;
use wave_dom::element::{FormControlState, NamespaceId, ReplacedData};
use wave_dom::{NodeId, NodeKind};
use wave_layout::geometry::PhysicalPoint;
use wind::atom::Atom;
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{MagicNativeFnPtr, NativeFnPtr, Vm};

use crate::events::{EventRegistry, TargetKey, event_category_bit, invoke_listener};
use crate::state::{
    HostObjData, WaveWindState, alloc_host_with_proto, install_accessor, install_ctor,
    install_data, install_method, make_dom_rect, make_js_array, make_proto, type_error,
    with_state, with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{
    WaveCharacterData, WaveDocument, WaveElement, WaveGeometry, WaveNode,
};

// ---------------------------------------------------------------------------
// Cross-module adapters (kept in one place so sibling module signatures are isolated)
// ---------------------------------------------------------------------------

fn ext_class_list(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, node: NodeId) -> Value {
    crate::cssom::get_or_create_class_list(vm, node)
}

fn ext_style_decl(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, node: NodeId) -> Value {
    crate::cssom::get_or_create_style_decl(vm, node)
}

fn ext_dataset(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, node: NodeId) -> Value {
    crate::cssom::get_or_create_dataset(vm, node)
}

fn ext_rel_list(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, node: NodeId) -> Value {
    crate::cssom::create_rel_list(vm, node)
}

fn ext_notify_child_list(
    target: NodeId,
    added: &[NodeId],
    removed: &[NodeId],
    prev_sibling: Option<NodeId>,
    next_sibling: Option<NodeId>,
) {
    crate::observers::notify_child_list(target, added, removed, prev_sibling, next_sibling);
}

fn ext_notify_attribute(target: NodeId, name: &str, old_value: Option<String>) {
    crate::observers::notify_attribute(target, name, old_value);
}

fn ext_notify_character_data(target: NodeId, old_value: Option<String>) {
    crate::observers::notify_character_data(target, old_value);
}

// ---------------------------------------------------------------------------
// Small value / node helpers
// ---------------------------------------------------------------------------

#[inline]
fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

#[inline]
fn arg_opt(args: &[Value], index: usize) -> Option<Value> {
    args.get(index).copied()
}

/// WebIDL `DOMString` conversion: ECMAScript `ToString` with the right number formatting
/// (`Infinity`, `NaN`, `-0`) and `ToPrimitive` order (`toString` then `valueOf`).
fn try_str_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<String, JsError> {
    if let Some(sid) = value.as_string() {
        if let Some(s) = vm.heap.strings.try_flat_ascii(sid) {
            return Ok(s.to_owned());
        }
        return Ok(vm.heap.strings.to_rust_string_lossy(sid));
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
    if value.is_object() || value.is_bigint() {
        let atom = vm.intern("String");
        if let Some(binding) = vm.global_binding(atom) {
            let ctor = binding.value;
            if wind::vm::is_callable(vm, ctor) {
                let result = vm.call_value(ctor, Value::UNDEFINED, &[value], host)?;
                if let Some(sid) = result.as_string() {
                    if let Some(s) = vm.heap.strings.try_flat_ascii(sid) {
                        return Ok(s.to_owned());
                    }
                    return Ok(vm.heap.strings.to_rust_string_lossy(sid));
                }
            }
        }
    }
    Ok(with_js_str(vm, value, |s| s.to_owned()))
}

/// Converts a JS value to a Rust `String` using the zero-copy bridge fast path.
fn str_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> String {
    match try_str_of(vm, host, value) {
        Ok(s) => s,
        Err(_) => with_js_str(vm, value, |s| s.to_owned()),
    }
}

fn arg_str(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], index: usize) -> String {
    str_of(vm, host, arg(args, index))
}

fn opt_str(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], index: usize) -> Option<String> {
    let v = arg_opt(args, index)?;
    if v.is_nullish() {
        return None;
    }
    Some(str_of(vm, host, v))
}

fn primitive_number(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Value {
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

fn f64_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> f64 {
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

fn arg_f64(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], index: usize) -> f64 {
    f64_of(vm, host, arg(args, index))
}

fn f64_to_i32(n: f64) -> i32 {
    if n.is_nan() || n.is_infinite() {
        return 0;
    }
    n.trunc().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

fn f64_to_u32(n: f64) -> u32 {
    if n.is_nan() || n <= 0.0 {
        return 0;
    }
    if n >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    n.trunc() as u32
}

fn arg_i32(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], index: usize) -> i32 {
    f64_to_i32(arg_f64(vm, host, args, index))
}

fn arg_u32(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], index: usize) -> u32 {
    f64_to_u32(arg_f64(vm, host, args, index))
}

/// WebIDL `unsigned long` conversion (ToUint32, modulo 2^32).
fn to_webidl_u32(n: f64) -> u32 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return 0;
    }
    n.trunc().rem_euclid(4294967296.0) as u32
}

fn arg_webidl_u32(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> u32 {
    to_webidl_u32(arg_f64(vm, host, args, index))
}

fn bool_of(vm: &Vm, value: Value) -> bool {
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
    !value.is_undefined()
}

fn arg_bool(vm: &Vm, args: &[Value], index: usize) -> bool {
    bool_of(vm, arg(args, index))
}

fn get_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.intern(name);
    wind::vm::get_property(vm, host, obj, atom)
}

fn set_prop(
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

fn get_prop_bool(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, name: &str) -> bool {
    get_prop(vm, host, obj, name)
        .map(|v| bool_of(vm, v))
        .unwrap_or(false)
}

fn get_prop_str(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, name: &str) -> String {
    match get_prop(vm, host, obj, name) {
        Ok(v) if !v.is_undefined() => str_of(vm, host, v),
        _ => String::new(),
    }
}

/// Stores an internal non-enumerable property on a JS object (used for per-reflector state).
fn set_internal(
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

fn get_internal(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Option<Value> {
    get_prop(vm, host, obj, name).ok().filter(|v| !v.is_undefined())
}

fn this_node(vm: &Vm, this: Value) -> Result<NodeId, JsError> {
    WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))
}

/// Stores a prototype id in Wind's GC-rooted hidden globals (thread-local ids go stale on GC).
fn declare_hidden_proto(vm: &mut Vm, name: &str, proto: ObjectId) {
    let atom = vm.intern(name);
    vm.declare_global(atom, Value::from_object(proto), true);
}

fn hidden_proto(vm: &mut Vm, name: &str) -> Option<ObjectId> {
    let atom = vm.intern(name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .and_then(|value| value.as_object())
}

fn set_reflector_proto(vm: &mut Vm, val: Value, proto: Option<ObjectId>) {
    if let (Some(obj), Some(proto)) = (val.as_object(), proto) {
        let mut header = vm.heap.header(obj);
        if header.proto != Some(proto) {
            header.proto = Some(proto);
            vm.heap.set_header(obj, &header);
        }
    }
}

fn wrap_node(vm: &mut Vm, node: NodeId) -> Value {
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

fn wrap_opt(vm: &mut Vm, node: Option<NodeId>) -> Value {
    match node {
        Some(n) => wrap_node(vm, n),
        None => Value::NULL,
    }
}

fn node_kind(vm: &Vm, node: NodeId) -> Option<NodeKind> {
    with_state(|s| s.page.doc.links(node).map(|l| l.kind))
}

fn is_fragment(vm: &Vm, node: NodeId) -> bool {
    with_state(|s| s.page.is_fragment(node))
}

fn is_connected(vm: &Vm, node: NodeId) -> bool {
    with_state(|s| s.page.is_connected(node))
}

fn local_name_string(vm: &Vm, node: NodeId) -> Option<String> {
    with_state(|s| s.page.local_name(node).map(|n| n.to_string()))
}

fn is_html_element(vm: &Vm, node: NodeId) -> bool {
    with_state(|s| {
        s.page
            .namespace(node)
            .is_some_and(|ns| ns.is_html())
    })
}

fn element_tag(vm: &Vm, node: NodeId) -> String {
    local_name_string(vm, node).unwrap_or_default()
}

fn attr_exists(vm: &Vm, node: NodeId, name: &str) -> bool {
    let local = LocalName::from(name);
    with_state(|s| s.page.has_attribute(node, &local))
}

fn attr_string(vm: &Vm, node: NodeId, name: &str) -> Option<String> {
    let local = LocalName::from(name);
    with_state(|s| s.page.get_attribute(node, &local).map(|(_, v)| v.to_owned()))
}

fn attr_reflect_get(vm: &mut Vm, node: NodeId, name: &str) -> Value {
    let local = LocalName::from(name);
    with_state_mut(|s| {
        if let Some((raw, text)) = s.page.get_attribute(node, &local) {
            s.strings.js_for_wave_interned(vm, raw, text)
        } else {
            s.strings.empty_str
        }
    })
}

fn set_attr_raw(vm: &mut Vm, node: NodeId, name: &str, value: &str) {
    let local = LocalName::from(name);
    let old = with_state_mut(|s| {
        let old = s.page.get_attribute(node, &local).map(|(_, v)| v.to_owned());
        s.page.set_attribute(node, local, value);
        old
    });
    bump_dom_epoch();
    ext_notify_attribute(node, name, old);
}

fn remove_attr_raw(vm: &mut Vm, node: NodeId, name: &str) {
    let local = LocalName::from(name);
    let removed = with_state_mut(|s| {
        let old = s.page.get_attribute(node, &local).map(|(_, v)| v.to_owned());
        let removed = s.page.remove_attribute(node, &local);
        (removed, old)
    });
    if removed.0 {
        bump_dom_epoch();
        ext_notify_attribute(node, name, removed.1);
    }
}

fn set_bool_attr(vm: &mut Vm, node: NodeId, name: &str, on: bool) {
    if on {
        set_attr_raw(vm, node, name, "");
    } else {
        remove_attr_raw(vm, node, name);
    }
}

fn attr_bool(vm: &Vm, node: NodeId, name: &str) -> bool {
    attr_exists(vm, node, name)
}

fn node_list_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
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
    make_js_array(vm, host, &items, proto)
}

fn make_plain_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: &[(&str, Value)],
) -> Value {
    make_plain_object_with_proto(vm, host, None, entries)
}

fn make_plain_object_with_proto(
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

fn global_proto(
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

fn global_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> Value {
    let Some(global) = vm.global_object else {
        return Value::UNDEFINED;
    };
    get_prop(vm, host, Value::from_object(global), name).unwrap_or(Value::UNDEFINED)
}

fn set_object_proto(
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

fn install_to_string_tag(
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
fn install_magic_accessor(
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

fn make_dom_exception_value(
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

fn throw_dom_exception(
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

fn str_value(vm: &mut Vm, text: &str) -> Value {
    intern_js_str(vm, text)
}

fn node_children(vm: &Vm, node: NodeId) -> Vec<NodeId> {
    with_state(|s| s.page.child_nodes(node))
}

fn parent_of(vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.parent_node(node))
}

fn first_child_of(vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.first_child(node))
}

fn next_sibling_of(vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.next_sibling(node))
}

fn prev_sibling_of(vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.prev_sibling(node))
}

fn next_element_sibling_of(vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.next_element_sibling(node))
}

fn prev_element_sibling_of(vm: &Vm, node: NodeId) -> Option<NodeId> {
    with_state(|s| s.page.prev_element_sibling(node))
}

fn element_children_of(vm: &Vm, node: NodeId) -> Vec<NodeId> {
    with_state(|s| s.page.element_children(node))
}

// ---------------------------------------------------------------------------
// Mutation helpers (keep observers + style/script connectivity in sync)
// ---------------------------------------------------------------------------

/// Marks a subtree's newly connected elements: `<style>` gets settled into the cascade,
/// `<link rel=stylesheet>` fetches its sheet, and `<script>` is queued in `pending_scripts`.
fn on_subtree_connected(vm: &mut Vm, root: NodeId) {
    if !is_connected(vm, root) {
        return;
    }
    let mut stack = vec![root];
    let mut styles: Vec<NodeId> = Vec::new();
    let mut scripts: Vec<NodeId> = Vec::new();
    let mut links: Vec<(NodeId, String)> = Vec::new();
    while let Some(node) = stack.pop() {
        if let Some(tag) = local_name_string(vm, node) {
            if is_html_element(vm, node) {
                match tag.as_str() {
                    "style" => styles.push(node),
                    "script" => scripts.push(node),
                    "link" => {
                        if let Some(rel) = attr_string(vm, node, "rel")
                            && rel
                                .split_ascii_whitespace()
                                .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                            && let Some(href) = attr_string(vm, node, "href")
                        {
                            links.push((node, href));
                        }
                    }
                    _ => {}
                }
            }
        }
        for child in node_children(vm, node) {
            stack.push(child);
        }
    }
    if !styles.is_empty() {
        with_state_mut(|s| {
            for node in styles {
                s.page.doc.update_style_element(node);
            }
            s.page.mark_mutated();
        });
    }
    if !links.is_empty() {
        for (node, href) in links {
            let fetched = with_state_mut(|s| s.fetch_resource("GET", &href));
            if let Some(resp) = fetched
                && resp.status < 400
                && let Ok(css) = std::str::from_utf8(&resp.body)
            {
                with_state_mut(|s| {
                    s.page.doc.add_linked_stylesheet(node, css, None);
                    s.page.mark_mutated();
                    if !s.pending_links.contains(&node) {
                        s.pending_links.push(node);
                    }
                });
            }
        }
    }
    if !scripts.is_empty() {
        with_state_mut(|s| {
            for node in scripts {
                if !s.pending_scripts.contains(&node) {
                    s.pending_scripts.push(node);
                }
            }
        });
    }
}

/// Removes all children of `parent`, notifying observers and returning the removed nodes.
fn remove_all_children(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, parent: NodeId) -> Vec<NodeId> {
    let children = node_children(vm, parent);
    if children.is_empty() {
        return children;
    }
    let in_main = is_in_main_document(vm, parent);
    with_state_mut(|s| {
        for &child in &children {
            s.page.remove_child(parent, child);
        }
    });
    bump_dom_epoch();
    ext_notify_child_list(parent, &[], &children, None, None);
    if in_main {
        for &child in &children {
            unregister_named_subtree(vm, host, child);
        }
    }
    children
}

/// Inserts `child` into `parent` before `reference` (or at the end), handling fragments and
/// notifying observers. Returns the list of nodes actually inserted.
fn dom_insert_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    child: NodeId,
    reference: Option<NodeId>,
) -> Result<Vec<NodeId>, JsError> {
    if !matches!(
        node_kind(vm, parent),
        Some(NodeKind::Element | NodeKind::Document | NodeKind::ShadowRoot)
    ) {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Node can only have children if it is a Document, DocumentFragment, or Element.",
        ));
    }
    if reference == Some(child) {
        return Ok(Vec::new());
    }
    let child_is_fragment = is_fragment(vm, child);
    let added: Vec<NodeId> = if child_is_fragment {
        node_children(vm, child)
    } else {
        vec![child]
    };
    let prev = match reference {
        Some(r) => prev_sibling_of(vm, r),
        None => with_state(|s| s.page.last_child(parent)),
    };
    let next = match reference {
        Some(r) => Some(r),
        None => None,
    };
    // Detach from any old parent first, so observers see the removal too.
    if let Some(old_parent) = parent_of(vm, child) {
        let old_prev = prev_sibling_of(vm, child);
        let old_next = next_sibling_of(vm, child);
        let ok = with_state_mut(|s| s.page.remove_child(old_parent, child));
        if ok {
            ext_notify_child_list(old_parent, &[], &[child], old_prev, old_next);
        }
    }
    let ok = with_state_mut(|s| s.page.insert_before(parent, child, reference));
    if !ok {
        return Err(JsError::new(ErrorKind::Error, "insertBefore failed"));
    }
    bump_dom_epoch();
    ext_notify_child_list(parent, &added, &[], prev, next);
    for &node in &added {
        on_subtree_connected(vm, node);
        if is_in_main_document(vm, parent) {
            register_named_subtree(vm, host, node);
        }
    }
    Ok(added)
}

fn dom_remove_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    child: NodeId,
) -> Result<(), JsError> {
    if parent_of(vm, child) != Some(parent) {
        return Err(JsError::new(
            ErrorKind::Error,
            "The node to be removed is not a child of this node.",
        ));
    }
    let in_main = is_in_main_document(vm, parent);
    let prev = prev_sibling_of(vm, child);
    let next = next_sibling_of(vm, child);
    let ok = with_state_mut(|s| s.page.remove_child(parent, child));
    if !ok {
        return Err(JsError::new(ErrorKind::Error, "removeChild failed"));
    }
    bump_dom_epoch();
    ext_notify_child_list(parent, &[], &[child], prev, next);
    if in_main {
        unregister_named_subtree(vm, host, child);
    }
    Ok(())
}

/// Converts arguments into nodes (strings become text nodes).
fn args_to_nodes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Vec<NodeId>, JsError> {
    let mut out = Vec::with_capacity(args.len());
    for &value in args {
        if let Some(node) = WaveWindState::unwrap_node(vm, value) {
            out.push(node);
        } else {
            let text = str_of(vm, host, value);
            let node = with_state_mut(|s| s.page.create_text_node(&text));
            out.push(node);
        }
    }
    Ok(out)
}

/// First following sibling of `node` that is not in `exclude` (spec's viable next sibling).
fn viable_next_sibling(vm: &Vm, node: NodeId, exclude: &[NodeId]) -> Option<NodeId> {
    let mut cur = next_sibling_of(vm, node);
    while let Some(sibling) = cur {
        if !exclude.contains(&sibling) {
            return Some(sibling);
        }
        cur = next_sibling_of(vm, sibling);
    }
    None
}

/// Inserts nodes relative to `node` for `before`/`after`/`replaceWith`.
fn insert_relative(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    args: &[Value],
    mode: RelativeInsert,
) -> Result<(), JsError> {
    let Some(parent) = parent_of(vm, node) else {
        // Detached node: `before`/`after` are no-ops, `replaceWith` removes nothing.
        return Ok(());
    };
    let nodes = args_to_nodes(vm, host, args)?;
    match mode {
        RelativeInsert::Before => {
            for &n in &nodes {
                dom_insert_before(vm, host, parent, n, Some(node))?;
            }
        }
        RelativeInsert::After => {
            let reference = viable_next_sibling(vm, node, &nodes);
            for &n in &nodes {
                dom_insert_before(vm, host, parent, n, reference)?;
            }
        }
        RelativeInsert::ReplaceWith => {
            if nodes.contains(&node) {
                let reference = viable_next_sibling(vm, node, &nodes);
                for &n in &nodes {
                    dom_insert_before(vm, host, parent, n, reference)?;
                }
            } else {
                for &n in &nodes {
                    dom_insert_before(vm, host, parent, n, Some(node))?;
                }
                dom_remove_child(vm, host, parent, node)?;
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum RelativeInsert {
    Before,
    After,
    ReplaceWith,
}

/// Unwraps a parsed full-document fragment (`<html><head>…</head><body>…</body></html>`) to its
/// body children so document.write and body.innerHTML never nest `<html>`/`<head>` in the body.
fn unwrap_body_document_nodes(vm: &mut Vm, nodes: Vec<NodeId>) -> Vec<NodeId> {
    let mut out = Vec::new();
    for node in nodes {
        let tag = local_name_string(vm, node);
        match tag.as_deref() {
            Some("html") => {
                let mut body_kids = None;
                let mut other = Vec::new();
                for child in node_children(vm, node) {
                    match local_name_string(vm, child).as_deref() {
                        Some("head") => {}
                        Some("body") => body_kids = Some(node_children(vm, child)),
                        _ => other.push(child),
                    }
                }
                if let Some(body) = body_kids {
                    out.extend(body);
                } else {
                    out.extend(other);
                }
            }
            Some("head") => {}
            Some("body") => out.extend(node_children(vm, node)),
            _ => out.push(node),
        }
    }
    out
}

/// Parses an HTML fragment in the context of `context` and returns detached child nodes.
fn parse_html_fragment_nodes(vm: &mut Vm, context: NodeId, html: &str) -> Vec<NodeId> {
    let (context_local, context_ns) = with_state(|s| {
        let local = s
            .page
            .local_name(context)
            .cloned()
            .unwrap_or_else(|| LocalName::from("div"));
        let ns = s
            .page
            .namespace(context)
            .unwrap_or(NamespaceId::Html);
        (local, ns)
    });
    let nodes = with_state_mut(|s| {
        let frag = s.page.doc.parse_fragment(html, context_local.clone(), context_ns, true);
        s.page.child_nodes(frag)
    });
    if *context_local == *"body" || *context_local == *"html" {
        unwrap_body_document_nodes(vm, nodes)
    } else {
        nodes
    }
}

// ---------------------------------------------------------------------------
// EventTarget
// ---------------------------------------------------------------------------

fn target_key_for(vm: &Vm, this: Value) -> Option<TargetKey> {
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        return Some(TargetKey::Node(node));
    }
    let id = this.as_object()?;
    if vm.global_object == Some(id) {
        return Some(TargetKey::Window);
    }
    Some(TargetKey::Object(id))
}

fn listener_options(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> (bool, bool, bool, Value) {
    if value.is_object() {
        let capture = get_prop_bool(vm, host, value, "capture");
        let once = get_prop_bool(vm, host, value, "once");
        let passive = get_prop_bool(vm, host, value, "passive");
        let signal = get_prop(vm, host, value, "signal").unwrap_or(Value::UNDEFINED);
        (capture, once, passive, signal)
    } else {
        (bool_of(vm, value), false, false, Value::UNDEFINED)
    }
}

fn et_add_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(key) = target_key_for(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let event_type = arg_str(vm, host, args, 0);
    if event_type.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let callback = arg(args, 1);
    if callback.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    if !callback.is_object() && !wind::vm::is_callable(vm, callback) {
        return Ok(Value::UNDEFINED);
    }
    let options = arg(args, 2);
    let (capture, once, passive, signal) = listener_options(vm, host, options);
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

fn et_remove_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(key) = target_key_for(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let event_type = arg_str(vm, host, args, 0);
    let callback = arg(args, 1);
    let options = arg(args, 2);
    let capture = if options.is_object() {
        get_prop_bool(vm, host, options, "capture")
    } else {
        bool_of(vm, options)
    };
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events.remove_listener(key, atom, callback, capture);
    });
    Ok(Value::UNDEFINED)
}

fn et_dispatch_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event = arg(args, 0);
    if !event.is_object() {
        return Err(type_error("Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'."));
    }
    let Some(key) = target_key_for(vm, this) else {
        return Ok(Value::TRUE);
    };
    let ok = dispatch_event_on(vm, host, key, this, event)?;
    Ok(if ok { Value::TRUE } else { Value::FALSE })
}

fn event_flag(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value, names: &[&str]) -> bool {
    for name in names {
        if let Ok(v) = get_prop(vm, host, event, name)
            && !v.is_undefined()
            && bool_of(vm, v)
        {
            return true;
        }
    }
    false
}

fn event_stop_propagation(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> bool {
    event_flag(
        vm,
        host,
        event,
        &[
            "_stopPropagation",
            "__stopPropagation",
            "__ks_stopPropagation",
            "cancelBubble",
        ],
    )
}

fn event_stop_immediate(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> bool {
    event_flag(
        vm,
        host,
        event,
        &[
            "_stopImmediatePropagation",
            "__stopImmediatePropagation",
            "__ks_stopImmediatePropagation",
        ],
    )
}

fn event_default_prevented(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> bool {
    event_flag(
        vm,
        host,
        event,
        &[
            "defaultPrevented",
            "_defaultPrevented",
            "__defaultPrevented",
            "__ks_defaultPrevented",
        ],
    )
}

fn event_type_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> String {
    match get_prop(vm, host, event, "type") {
        Ok(v) if !v.is_undefined() => str_of(vm, host, v),
        _ => String::new(),
    }
}

fn event_bubbles(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> bool {
    match get_prop(vm, host, event, "bubbles") {
        Ok(v) if !v.is_undefined() => bool_of(vm, v),
        _ => false,
    }
}

fn target_key_value(vm: &mut Vm, key: TargetKey) -> Value {
    match key {
        TargetKey::Window => vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object),
        TargetKey::Node(node) => wrap_node(vm, node),
        TargetKey::Object(id) => Value::from_object(id),
    }
}

fn set_event_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
    name: &str,
    value: Value,
) {
    let _ = set_prop(vm, host, event, name, value);
}

/// Dispatches `event_val` on `target_val` with full capture -> target -> bubble propagation.
/// Returns `Ok(true)` when the event was not canceled, `Ok(false)` when `preventDefault` won.
pub fn dispatch_event_on(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_key: TargetKey,
    target_val: Value,
    event_val: Value,
) -> Result<bool, JsError> {
    if !event_val.is_object() {
        return Err(type_error("dispatchEvent requires an Event object"));
    }
    let event_type = event_type_string(vm, host, event_val);
    let bubbles = event_bubbles(vm, host, event_val);
    let atom = vm.intern(&event_type);
    let cat_bit = event_category_bit(&event_type);

    let path = with_state(|s| EventRegistry::build_path(&s.page.doc, target_key));

    let previous_event = with_state(|s| s.events.current_event);
    with_state_mut(|s| s.events.current_event = event_val);

    set_event_field(vm, host, event_val, "target", target_val);
    set_event_field(vm, host, event_val, "srcElement", target_val);
    {
        let mut path_values = Vec::with_capacity(path.len());
        for &key in &path {
            path_values.push(target_key_value(vm, key));
        }
        let path_array = make_js_array(vm, host, &path_values, None);
        set_event_field(vm, host, event_val, "__ks_path", path_array);
    }

    let mut stop_immediate = false;

    // Capture phase: outermost ancestor down to the target's parent.
    if path.len() > 1 && !event_stop_propagation(vm, host, event_val) {
        for &key in path.iter().skip(1).rev() {
            if event_stop_propagation(vm, host, event_val) {
                break;
            }
            let current = target_key_value(vm, key);
            set_event_field(vm, host, event_val, "currentTarget", current);
            set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(1));
            let listeners =
                with_state_mut(|s| s.events.take_matching(key, atom, cat_bit, true, false));
            for listener in listeners {
                if event_stop_immediate(vm, host, event_val) {
                    stop_immediate = true;
                    break;
                }
                if let Err(err) = invoke_listener(vm, host, listener, current, event_val) {
                    with_state_mut(|s| s.errors.push(format!("{err:?}")));
                }
            }
            if stop_immediate {
                break;
            }
        }
    }

    // At-target phase.
    if !stop_immediate {
        let current = target_val;
        set_event_field(vm, host, event_val, "currentTarget", current);
        set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(2));
        let listeners =
            with_state_mut(|s| s.events.take_matching(target_key, atom, cat_bit, false, true));
        for listener in &listeners {
            if event_stop_immediate(vm, host, event_val) {
                stop_immediate = true;
                break;
            }
            if let Err(err) = invoke_listener(vm, host, *listener, current, event_val) {
                with_state_mut(|s| s.errors.push(format!("{err:?}")));
            }
        }
        if !stop_immediate {
            // Own `on<type>` handler properties (e.g. `window.onload = fn`) are not registered
            // through `addEventListener`, so invoke them after the listener list.
            let on_name = format!("on{event_type}");
            if let Ok(handler) = get_prop(vm, host, target_val, &on_name)
                && wind::vm::is_callable(vm, handler)
                && !listeners.contains(&handler)
                && let Err(err) = invoke_listener(vm, host, handler, target_val, event_val)
            {
                with_state_mut(|s| s.errors.push(format!("{err:?}")));
            }
        }
    }

    // Bubble phase: parent up to Window.
    if bubbles && !stop_immediate && !event_stop_propagation(vm, host, event_val) {
        for &key in path.iter().skip(1) {
            if event_stop_propagation(vm, host, event_val) {
                break;
            }
            let current = target_key_value(vm, key);
            set_event_field(vm, host, event_val, "currentTarget", current);
            set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(3));
            let listeners =
                with_state_mut(|s| s.events.take_matching(key, atom, cat_bit, false, false));
            for listener in listeners {
                if event_stop_immediate(vm, host, event_val) {
                    stop_immediate = true;
                    break;
                }
                if let Err(err) = invoke_listener(vm, host, listener, current, event_val) {
                    with_state_mut(|s| s.errors.push(format!("{err:?}")));
                }
            }
            if stop_immediate {
                break;
            }
        }
    }

    set_event_field(vm, host, event_val, "currentTarget", Value::NULL);
    set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(0));

    with_state_mut(|s| s.events.current_event = previous_event);

    Ok(!event_default_prevented(vm, host, event_val))
}

fn et_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = with_state(|s| s.protos.event_target);
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(_vm.intrinsics.object_proto);
    let id = _vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    Ok(Value::from_object(id))
}

// ---------------------------------------------------------------------------
// Node
// ---------------------------------------------------------------------------

fn node_type(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if get_internal(vm, host, this, "__ks_cdata").is_some() {
        return Ok(Value::from_u32(4));
    }
    let ty = with_state(|s| s.page.node_type(node));
    Ok(Value::from_u32(u32::from(ty)))
}

fn node_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if get_internal(vm, host, this, "__ks_cdata").is_some() {
        return Ok(str_value(vm, "#cdata-section"));
    }
    if let Some(kind) = node_kind(vm, node) {
        match kind {
            NodeKind::Element => {
                let (local, is_html) = with_state(|s| {
                    let local = s
                        .page
                        .local_name(node)
                        .cloned()
                        .unwrap_or_else(|| LocalName::from(""));
                    let is_html = s.page.namespace(node).is_some_and(|n| n.is_html());
                    (local, is_html)
                });
                let value = with_state_mut(|s| {
                    let id = s.strings.intern_local_name(vm, local);
                    if is_html {
                        s.strings.upper_js(id)
                    } else {
                        s.strings.lower_js(id)
                    }
                });
                return Ok(value);
            }
            NodeKind::Text => return Ok(with_state(|s| s.strings.text_node_name)),
            NodeKind::Comment => return Ok(with_state(|s| s.strings.comment_node_name)),
            NodeKind::Document if is_fragment(vm, node) => {
                return Ok(with_state(|s| s.strings.frag_node_name));
            }
            NodeKind::Document => return Ok(with_state(|s| s.strings.doc_node_name)),
            NodeKind::DocumentType => {
                let name = with_state(|s| {
                    s.page
                        .doc
                        .doctype_info(node)
                        .map(|d| d.name.clone())
                        .unwrap_or_default()
                });
                return Ok(str_value(vm, &name));
            }
            NodeKind::ShadowRoot => return Ok(str_value(vm, "#document-fragment")),
            NodeKind::ProcessingInstruction => return Ok(str_value(vm, "#processing-instruction")),
        }
    }
    Ok(Value::NULL)
}

fn node_owner_document(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let kind = node_kind(vm, node);
    if kind == Some(NodeKind::Document) && !is_fragment(vm, node) {
        return Ok(Value::NULL);
    }
    if let Some(doc) = get_internal(vm, host, this, "__ks_owner_document") {
        return Ok(doc);
    }
    let root = with_state(|s| s.page.document_root());
    Ok(wrap_node(vm, root))
}

fn node_parent_node(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, parent_of(vm, node)))
}

fn node_parent_element(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let parent = with_state(|s| s.page.parent_element(node));
    Ok(wrap_opt(vm, parent))
}

fn node_first_child(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, first_child_of(vm, node)))
}

fn node_last_child(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let last = with_state(|s| s.page.last_child(node));
    Ok(wrap_opt(vm, last))
}

fn node_next_sibling(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, next_sibling_of(vm, node)))
}

fn node_previous_sibling(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, prev_sibling_of(vm, node)))
}

fn node_child_nodes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let children = node_children(vm, node);
    Ok(node_list_value(vm, host, children, false))
}

fn node_is_connected(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(if is_connected(vm, node) { Value::TRUE } else { Value::FALSE })
}

fn node_base_uri(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let url = with_state(|s| s.url.to_string());
    Ok(str_value(vm, &url))
}

fn node_text_content(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if matches!(node_kind(vm, node), Some(NodeKind::Document | NodeKind::DocumentType))
        && !is_fragment(vm, node)
    {
        return Ok(Value::NULL);
    }
    if matches!(
        node_kind(vm, node),
        Some(NodeKind::Text | NodeKind::Comment | NodeKind::ProcessingInstruction)
    ) {
        if let Some(v) = get_internal(vm, host, this, "__ks_char_utf16")
            && v.is_string()
        {
            return Ok(v);
        }
        if node_kind(vm, node) == Some(NodeKind::ProcessingInstruction) {
            return Ok(pi_data_value(vm, host, this, node));
        }
    }
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}

fn node_text_content_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if matches!(node_kind(vm, node), Some(NodeKind::Document | NodeKind::DocumentType))
        && !is_fragment(vm, node)
    {
        return Ok(Value::UNDEFINED);
    }
    if is_char_data_node(vm, node) {
        let value = arg(args, 0);
        let units = if value.is_null() {
            Vec::new()
        } else {
            value_to_utf16(vm, host, value)
        };
        write_char_data_units(vm, host, this, node, &units);
        return Ok(Value::UNDEFINED);
    }
    let value = arg(args, 0);
    let text = if value.is_null() { String::new() } else { str_of(vm, host, value) };
    let old_children = node_children(vm, node);
    let old_text = with_state(|s| s.page.data(node).map(str::to_owned));
    let was_char_data = old_text.is_some();
    with_state_mut(|s| {
        s.page.set_text_content(node, &text);
    });
    if let Some(old) = old_text {
        ext_notify_character_data(node, Some(old));
    } else {
        ext_notify_child_list(node, &[], &old_children, None, None);
    }
    let new_children = node_children(vm, node);
    if !was_char_data {
        ext_notify_child_list(node, &new_children, &[], None, None);
        for child in new_children {
            on_subtree_connected(vm, child);
        }
    } else if let Some(child) = new_children.first() {
        on_subtree_connected(vm, *child);
    }
    Ok(Value::UNDEFINED)
}

fn node_node_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if matches!(
        node_kind(vm, node),
        Some(NodeKind::Text | NodeKind::Comment | NodeKind::ProcessingInstruction)
    ) {
        if let Some(v) = get_internal(vm, host, this, "__ks_char_utf16")
            && v.is_string()
        {
            return Ok(v);
        }
        if node_kind(vm, node) == Some(NodeKind::ProcessingInstruction) {
            return Ok(pi_data_value(vm, host, this, node));
        }
    }
    let data = with_state(|s| s.page.data(node).map(str::to_owned));
    match data {
        Some(text) => Ok(str_value(vm, &text)),
        None => Ok(Value::NULL),
    }
}

fn node_node_value_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let is_char = is_char_data_node(vm, node);
    if !is_char {
        return Ok(Value::UNDEFINED);
    }
    let value = arg(args, 0);
    let units = if value.is_null() {
        Vec::new()
    } else {
        value_to_utf16(vm, host, value)
    };
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

fn node_append_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let child_val = arg(args, 0);
    let Some(child) = WaveWindState::unwrap_node(vm, child_val) else {
        return Err(type_error("Failed to execute 'appendChild': parameter 1 is not of type 'Node'."));
    };
    dom_insert_before(vm, host, parent, child, None)?;
    Ok(child_val)
}

fn node_insert_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let child_val = arg(args, 0);
    let Some(child) = WaveWindState::unwrap_node(vm, child_val) else {
        return Err(type_error("Failed to execute 'insertBefore': parameter 1 is not of type 'Node'."));
    };
    let ref_val = arg(args, 1);
    let reference = if ref_val.is_nullish() {
        None
    } else {
        match WaveWindState::unwrap_node(vm, ref_val) {
            Some(r) => Some(r),
            None => return Err(type_error("insertBefore reference is not a Node")),
        }
    };
    dom_insert_before(vm, host, parent, child, reference)?;
    Ok(child_val)
}

fn node_remove_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let child_val = arg(args, 0);
    let Some(child) = WaveWindState::unwrap_node(vm, child_val) else {
        return Err(type_error("Failed to execute 'removeChild': parameter 1 is not of type 'Node'."));
    };
    dom_remove_child(vm, host, parent, child)?;
    Ok(child_val)
}

fn node_replace_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let new_val = arg(args, 0);
    let old_val = arg(args, 1);
    let Some(new_child) = WaveWindState::unwrap_node(vm, new_val) else {
        return Err(type_error("replaceChild: new child is not a Node"));
    };
    let Some(old_child) = WaveWindState::unwrap_node(vm, old_val) else {
        return Err(type_error("replaceChild: old child is not a Node"));
    };
    if parent_of(vm, old_child) != Some(parent) {
        return Err(JsError::new(ErrorKind::Error, "The node to be replaced is not a child of this node."));
    }
    dom_insert_before(vm, host, parent, new_child, Some(old_child))?;
    dom_remove_child(vm, host, parent, old_child)?;
    Ok(old_val)
}

fn node_has_child_nodes(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let has = with_state(|s| s.page.has_child_nodes(node));
    Ok(if has { Value::TRUE } else { Value::FALSE })
}

fn node_contains(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(other) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Ok(Value::FALSE);
    };
    let result = with_state(|s| s.page.contains(node, other));
    Ok(if result { Value::TRUE } else { Value::FALSE })
}

fn node_get_root_node(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let root = with_state(|s| s.page.get_root_node(node));
    Ok(wrap_node(vm, root))
}

fn node_is_same_node(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let other = WaveWindState::unwrap_node(vm, arg(args, 0));
    Ok(if other == Some(node) { Value::TRUE } else { Value::FALSE })
}

fn nodes_equal(vm: &Vm, a: NodeId, b: NodeId) -> bool {
    if a == b {
        return true;
    }
    let (kind_a, kind_b) = (node_kind(vm, a), node_kind(vm, b));
    if kind_a != kind_b {
        return false;
    }
    match kind_a {
        Some(NodeKind::Text | NodeKind::Comment) => {
            let da = with_state(|s| s.page.data(a).map(str::to_owned));
            let db = with_state(|s| s.page.data(b).map(str::to_owned));
            da == db
        }
        Some(NodeKind::ProcessingInstruction) => {
            let pa = with_state(|s| {
                s.page
                    .doc
                    .pi_info(a)
                    .map(|i| (i.target.clone(), i.data.clone()))
            });
            let pb = with_state(|s| {
                s.page
                    .doc
                    .pi_info(b)
                    .map(|i| (i.target.clone(), i.data.clone()))
            });
            pa == pb
        }
        Some(NodeKind::DocumentType) => {
            let da = with_state(|s| s.page.doc.doctype_info(a).map(|d| d.name.clone()));
            let db = with_state(|s| s.page.doc.doctype_info(b).map(|d| d.name.clone()));
            da == db
        }
        Some(NodeKind::Element) => {
            let (name_a, ns_a, attrs_a) = element_signature(vm, a);
            let (name_b, ns_b, attrs_b) = element_signature(vm, b);
            if name_a != name_b || ns_a != ns_b || attrs_a != attrs_b {
                return false;
            }
            let ca = node_children(vm, a);
            let cb = node_children(vm, b);
            if ca.len() != cb.len() {
                return false;
            }
            ca.iter().zip(cb.iter()).all(|(&x, &y)| nodes_equal(vm, x, y))
        }
        Some(NodeKind::Document | NodeKind::ShadowRoot) | None => {
            let ca = node_children(vm, a);
            let cb = node_children(vm, b);
            if ca.len() != cb.len() {
                return false;
            }
            ca.iter().zip(cb.iter()).all(|(&x, &y)| nodes_equal(vm, x, y))
        }
        _ => true,
    }
}

fn element_signature(vm: &Vm, node: NodeId) -> (String, Option<NamespaceId>, Vec<(String, String)>) {
    let name = local_name_string(vm, node).unwrap_or_default();
    let ns = with_state(|s| s.page.namespace(node));
    let attrs = with_state(|s| {
        let mut out = Vec::new();
        if let Some(el) = s.page.doc.element(node) {
            let pool = s.page.doc.attr_pool();
            let strings = s.page.doc.strings();
            for attr in el.attrs(pool) {
                out.push((attr.local.to_string(), strings.get(attr.value).to_owned()));
            }
        }
        out
    });
    (name, ns, attrs)
}

fn node_is_equal_node(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(other) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Ok(Value::FALSE);
    };
    Ok(if nodes_equal(vm, node, other) { Value::TRUE } else { Value::FALSE })
}

fn normalize_subtree(vm: &mut Vm, node: NodeId) {
    let mut children = node_children(vm, node);
    // Merge adjacent text nodes and drop empty text nodes.
    let mut i = 0;
    while i < children.len() {
        let child = children[i];
        if node_kind(vm, child) == Some(NodeKind::Text) {
            let data = with_state(|s| s.page.data(child).map(str::to_owned).unwrap_or_default());
            if data.is_empty() {
                let parent = parent_of(vm, child);
                if let Some(p) = parent {
                    let prev = prev_sibling_of(vm, child);
                    let next = next_sibling_of(vm, child);
                    with_state_mut(|s| {
                        s.page.remove_child(p, child);
                    });
                    ext_notify_child_list(p, &[], &[child], prev, next);
                }
                children.remove(i);
                continue;
            }
            if i + 1 < children.len() && node_kind(vm, children[i + 1]) == Some(NodeKind::Text) {
                let next = children[i + 1];
                let next_data = with_state(|s| s.page.data(next).map(str::to_owned).unwrap_or_default());
                let combined = format!("{data}{next_data}");
                let old = with_state_mut(|s| {
                    let old = s.page.data(child).map(str::to_owned);
                    s.page.set_data(child, &combined);
                    old
                });
                ext_notify_character_data(child, old);
                let p = parent_of(vm, next);
                let prev = prev_sibling_of(vm, next);
                let nexts = next_sibling_of(vm, next);
                if let Some(p) = p {
                    with_state_mut(|s| {
                        s.page.remove_child(p, next);
                    });
                    ext_notify_child_list(p, &[], &[next], prev, nexts);
                }
                children.remove(i + 1);
                continue;
            }
        } else {
            normalize_subtree(vm, child);
        }
        i += 1;
    }
}

fn node_normalize(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    normalize_subtree(vm, node);
    Ok(Value::UNDEFINED)
}

fn node_compare_document_position(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(other) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Err(type_error("compareDocumentPosition requires a Node"));
    };
    if node == other {
        return Ok(Value::from_i32(0));
    }
    const CONTAINS: i32 = 8;
    const CONTAINED_BY: i32 = 16;
    const PRECEDING: i32 = 2;
    const FOLLOWING: i32 = 4;
    const DISCONNECTED: i32 = 1;
    const IMPLEMENTATION_SPECIFIC: i32 = 32;
    let node_contains_other = with_state(|s| s.page.contains(node, other));
    if node_contains_other {
        return Ok(Value::from_i32(CONTAINED_BY | FOLLOWING));
    }
    let other_contains_node = with_state(|s| s.page.contains(other, node));
    if other_contains_node {
        return Ok(Value::from_i32(CONTAINS | PRECEDING));
    }
    // Same tree? If roots differ, disconnected.
    let root_a = with_state(|s| s.page.get_root_node(node));
    let root_b = with_state(|s| s.page.get_root_node(other));
    if root_a != root_b {
        return Ok(Value::from_i32(DISCONNECTED | IMPLEMENTATION_SPECIFIC));
    }
    // Compare tree order by walking ancestors of both and finding first differing child.
    let mut path_a = Vec::new();
    let mut cur = node;
    while let Some(p) = parent_of(vm, cur) {
        path_a.push(cur);
        cur = p;
    }
    path_a.push(cur);
    let mut path_b = Vec::new();
    let mut cur = other;
    while let Some(p) = parent_of(vm, cur) {
        path_b.push(cur);
        cur = p;
    }
    path_b.push(cur);
    let mut i = path_a.len();
    let mut j = path_b.len();
    let mut common = None;
    while i > 0 && j > 0 && path_a[i - 1] == path_b[j - 1] {
        common = Some(path_a[i - 1]);
        i -= 1;
        j -= 1;
    }
    if let Some(common_parent) = common {
        let child_a = if i > 0 { Some(path_a[i - 1]) } else { None };
        let child_b = if j > 0 { Some(path_b[j - 1]) } else { None };
        if let (Some(a), Some(b)) = (child_a, child_b) {
            let mut c = first_child_of(vm, common_parent);
            while let Some(x) = c {
                if x == a {
                    return Ok(Value::from_i32(FOLLOWING));
                }
                if x == b {
                    return Ok(Value::from_i32(PRECEDING));
                }
                c = next_sibling_of(vm, x);
            }
        }
    }
    Ok(Value::from_i32(PRECEDING | FOLLOWING | IMPLEMENTATION_SPECIFIC))
}

fn node_clone_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let deep = arg_bool(vm, args, 0);
    let cloned = with_state_mut(|s| s.page.clone_node(node, deep));
    let val = wrap_node(vm, cloned);
    if get_internal(vm, host, this, "__ks_cdata").is_some() {
        stamp_cdata(vm, host, val);
    }
    Ok(val)
}

// ---------------------------------------------------------------------------
// CharacterData / Text / Comment / DocumentType
// ---------------------------------------------------------------------------

fn is_char_data_node(vm: &Vm, node: NodeId) -> bool {
    matches!(
        node_kind(vm, node),
        Some(NodeKind::Text | NodeKind::Comment | NodeKind::ProcessingInstruction)
    )
}

/// Current data of a ProcessingInstruction, preferring the mutable JS-side override.
fn pi_data_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, node: NodeId) -> Value {
    if let Some(v) = get_internal(vm, host, this, "__ks_pi_data") {
        return v;
    }
    let text = with_state(|s| {
        s.page
            .doc
            .pi_info(node)
            .map(|info| info.data.clone())
            .unwrap_or_default()
    });
    str_value(vm, &text)
}

fn value_to_utf16(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Vec<u16> {
    if let Some(sid) = value.as_string() {
        return vm.heap.strings.code_units(sid);
    }
    let text = str_of(vm, host, value);
    text.encode_utf16().collect()
}

fn char_data_units(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
) -> Vec<u16> {
    if let Some(v) = get_internal(vm, host, this, "__ks_char_utf16")
        && let Some(sid) = v.as_string()
    {
        return vm.heap.strings.code_units(sid);
    }
    if node_kind(vm, node) == Some(NodeKind::ProcessingInstruction) {
        let value = pi_data_value(vm, host, this, node);
        return value_to_utf16(vm, host, value);
    }
    let text = with_state(|s| s.page.data(node).map(str::to_owned).unwrap_or_default());
    text.encode_utf16().collect()
}

fn write_char_data_units(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
    units: &[u16],
) {
    if node_kind(vm, node) == Some(NodeKind::ProcessingInstruction) {
        let old = with_state(|s| s.page.doc.pi_info(node).map(|info| info.data.clone()));
        let value = Value::from_string(vm.heap.strings.intern_utf16(units));
        set_internal(vm, host, this, "__ks_pi_data", value);
        ext_notify_character_data(node, old);
        return;
    }
    let lossy = String::from_utf16_lossy(units);
    let old = with_state_mut(|s| {
        let old = s.page.data(node).map(str::to_owned);
        s.page.set_data(node, &lossy);
        old
    });
    let exact = if lossy.encode_utf16().eq(units.iter().copied()) {
        Value::UNDEFINED
    } else {
        Value::from_string(vm.heap.strings.intern_utf16(units))
    };
    set_internal(vm, host, this, "__ks_char_utf16", exact);
    ext_notify_character_data(node, old);
}

fn char_data_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(v) = get_internal(vm, host, this, "__ks_char_utf16")
        && v.is_string()
    {
        return Ok(v);
    }
    if node_kind(vm, node) == Some(NodeKind::ProcessingInstruction) {
        return Ok(pi_data_value(vm, host, this, node));
    }
    let text = with_state(|s| s.page.data(node).map(str::to_owned).unwrap_or_default());
    Ok(str_value(vm, &text))
}

fn char_data_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    let units = if value.is_null() {
        Vec::new()
    } else {
        value_to_utf16(vm, host, value)
    };
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

fn char_data_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let len = char_data_units(vm, host, this, node).len();
    Ok(Value::from_u32(len as u32))
}

fn char_data_whole_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if node_kind(vm, node) != Some(NodeKind::Text) {
        let units = char_data_units(vm, host, this, node);
        return Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)));
    }
    let mut start = node;
    while let Some(prev) = prev_sibling_of(vm, start) {
        if node_kind(vm, prev) == Some(NodeKind::Text) {
            start = prev;
        } else {
            break;
        }
    }
    let mut out: Vec<u16> = Vec::new();
    let mut cur = Some(start);
    while let Some(n) = cur {
        if node_kind(vm, n) != Some(NodeKind::Text) {
            break;
        }
        let val = wrap_node(vm, n);
        out.extend_from_slice(&char_data_units(vm, host, val, n));
        cur = next_sibling_of(vm, n);
    }
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&out)))
}

fn char_data_substring_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error("substringData requires 2 arguments"));
    }
    let node = this_node(vm, this)?;
    let offset = arg_webidl_u32(vm, host, args, 0) as usize;
    let count = arg_webidl_u32(vm, host, args, 1) as usize;
    let units = char_data_units(vm, host, this, node);
    if offset > units.len() {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The offset is larger than the node's length.",
        ));
    }
    let end = offset.saturating_add(count).min(units.len());
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&units[offset..end])))
}

fn char_data_append_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("appendData requires 1 argument"));
    }
    let node = this_node(vm, this)?;
    let mut units = char_data_units(vm, host, this, node);
    units.extend(value_to_utf16(vm, host, arg(args, 0)));
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

fn char_data_insert_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error("insertData requires 2 arguments"));
    }
    let node = this_node(vm, this)?;
    let offset = arg_webidl_u32(vm, host, args, 0) as usize;
    let mut units = char_data_units(vm, host, this, node);
    if offset > units.len() {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The offset is larger than the node's length.",
        ));
    }
    let extra = value_to_utf16(vm, host, arg(args, 1));
    units.splice(offset..offset, extra);
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

fn char_data_delete_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error("deleteData requires 2 arguments"));
    }
    let node = this_node(vm, this)?;
    let offset = arg_webidl_u32(vm, host, args, 0) as usize;
    let count = arg_webidl_u32(vm, host, args, 1) as usize;
    let mut units = char_data_units(vm, host, this, node);
    if offset > units.len() {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The offset is larger than the node's length.",
        ));
    }
    let end = offset.saturating_add(count).min(units.len());
    units.drain(offset..end);
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

fn char_data_replace_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if args.len() < 3 {
        return Err(type_error("replaceData requires 3 arguments"));
    }
    let node = this_node(vm, this)?;
    let offset = arg_webidl_u32(vm, host, args, 0) as usize;
    let count = arg_webidl_u32(vm, host, args, 1) as usize;
    let mut units = char_data_units(vm, host, this, node);
    if offset > units.len() {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The offset is larger than the node's length.",
        ));
    }
    let end = offset.saturating_add(count).min(units.len());
    let extra = value_to_utf16(vm, host, arg(args, 2));
    units.splice(offset..end, extra);
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

fn char_data_split_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("splitText requires 1 argument"));
    }
    let node = this_node(vm, this)?;
    if node_kind(vm, node) != Some(NodeKind::Text) {
        return Err(JsError::new(ErrorKind::Error, "splitText requires a Text node"));
    }
    let offset = arg_webidl_u32(vm, host, args, 0) as usize;
    let units = char_data_units(vm, host, this, node);
    if offset > units.len() {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The offset is larger than the node's length.",
        ));
    }
    let tail = units[offset..].to_vec();
    write_char_data_units(vm, host, this, node, &units[..offset]);
    let tail_lossy = String::from_utf16_lossy(&tail);
    let new_node = with_state_mut(|s| s.page.create_text_node(&tail_lossy));
    let new_val = wrap_node(vm, new_node);
    if !tail_lossy.encode_utf16().eq(tail.iter().copied()) {
        let exact = Value::from_string(vm.heap.strings.intern_utf16(&tail));
        set_internal(vm, host, new_val, "__ks_char_utf16", exact);
    }
    if let Some(parent) = parent_of(vm, node) {
        let reference = next_sibling_of(vm, node);
        dom_insert_before(vm, host, parent, new_node, reference)?;
    }
    Ok(new_val)
}

fn char_data_remove(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(parent) = parent_of(vm, node) {
        dom_remove_child(vm, host, parent, node)?;
    }
    Ok(Value::UNDEFINED)
}

fn char_data_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::Before)?;
    Ok(Value::UNDEFINED)
}

fn char_data_after(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::After)?;
    Ok(Value::UNDEFINED)
}

fn char_data_replace_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::ReplaceWith)?;
    Ok(Value::UNDEFINED)
}

fn char_data_next_element_sibling(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, next_element_sibling_of(vm, node)))
}

fn char_data_prev_element_sibling(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, prev_element_sibling_of(vm, node)))
}

fn doctype_name(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let name = with_state(|s| {
        s.page
            .doc
            .doctype_info(node)
            .map(|d| d.name.clone())
            .unwrap_or_default()
    });
    Ok(str_value(vm, &name))
}

fn doctype_public_id(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let id = with_state(|s| {
        s.page
            .doc
            .doctype_info(node)
            .map(|d| d.public_id.clone())
            .unwrap_or_default()
    });
    Ok(str_value(vm, &id))
}

fn doctype_system_id(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let id = with_state(|s| {
        s.page
            .doc
            .doctype_info(node)
            .map(|d| d.system_id.clone())
            .unwrap_or_default()
    });
    Ok(str_value(vm, &id))
}

fn text_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let data = match args.first() {
        Some(v) if !v.is_undefined() => str_of(vm, host, *v),
        _ => String::new(),
    };
    let node = with_state_mut(|s| s.page.create_text_node(&data));
    Ok(wrap_node(vm, node))
}

fn comment_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let data = match args.first() {
        Some(v) if !v.is_undefined() => str_of(vm, host, *v),
        _ => String::new(),
    };
    let node = with_state_mut(|s| s.page.create_comment(&data));
    Ok(wrap_node(vm, node))
}

// ---------------------------------------------------------------------------
// NodeList / HTMLCollection / DOMRect
// ---------------------------------------------------------------------------

fn list_item(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    collection_refresh_if_stale(vm, host, this)?;
    let index = arg_i32(vm, host, args, 0);
    if index < 0 {
        return Ok(Value::NULL);
    }
    let value = wind::vm::get_element(vm, host, this, Value::from_i32(index))?;
    if value.is_undefined() || value.is_null() {
        Ok(Value::NULL)
    } else {
        Ok(value)
    }
}

fn list_named_item(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    collection_refresh_if_stale(vm, host, this)?;
    let name = arg_str(vm, host, args, 0);
    if name.is_empty() {
        return Ok(Value::NULL);
    }
    let length = get_prop(vm, host, this, "length")
        .ok()
        .map(|v| f64_to_u32(f64_of(vm, host, v)))
        .unwrap_or(0);
    for i in 0..length {
        let item = wind::vm::get_element(vm, host, this, Value::from_i32(i as i32))?;
        if let Some(node) = WaveWindState::unwrap_node(vm, item) {
            let id = attr_string(vm, node, "id").unwrap_or_default();
            if id == name {
                return Ok(item);
            }
            let attr_name = attr_string(vm, node, "name").unwrap_or_default();
            if attr_name == name {
                return Ok(item);
            }
        }
    }
    Ok(Value::NULL)
}

const NAMED_SEP: char = '\u{1f}';
const COLLECTION_PROTO_INDEX_COUNT: u16 = 64;

thread_local! {
    static DOM_MUTATION_EPOCH: Cell<u64> = const { Cell::new(1) };
}

#[inline]
fn bump_dom_epoch() {
    DOM_MUTATION_EPOCH.with(|c| c.set(c.get().wrapping_add(1)));
}

#[inline]
fn current_dom_epoch() -> u64 {
    DOM_MUTATION_EPOCH.with(|c| c.get())
}

fn split_names(text: &str) -> Vec<String> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split(NAMED_SEP).map(|s| s.to_owned()).collect()
    }
}

fn symbol_key_value(vm: &mut Vm, key: &str) -> Value {
    let sym = wind::builtins::symbol::symbol_for_key(vm, key);
    Value::from_symbol(sym)
}

fn get_symbol_prop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, key: &str) -> Value {
    let sym = wind::builtins::symbol::symbol_for_key(vm, key);
    let atom = Atom::from_symbol(sym);
    wind::vm::get_property(vm, host, obj, atom).unwrap_or(Value::UNDEFINED)
}

fn set_symbol_prop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, key: &str, value: Value) {
    let key_val = symbol_key_value(vm, key);
    let desc = PropDesc::data(value, true, false, true);
    let _ = wind::vm::define_own_property(vm, host, obj, key_val, &desc);
}

fn named_list_array(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, owner: Value, key: &str) -> Value {
    if let Some(v) = get_internal(vm, host, owner, key)
        && v.is_object()
    {
        return v;
    }
    let arr = make_js_array(vm, host, &[], None);
    set_internal(vm, host, owner, key, arr);
    arr
}

fn js_array_len(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, arr: Value) -> u32 {
    get_prop(vm, host, arr, "length")
        .ok()
        .map(|v| f64_to_u32(f64_of(vm, host, v)))
        .unwrap_or(0)
}

fn named_index_lookup(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    owner: Value,
    prefix: &str,
    name: &str,
) -> Option<u16> {
    let key = format!("{prefix}{name}");
    let v = get_internal(vm, host, owner, &key)?;
    let idx = v.as_i32()?;
    if (0..=i32::from(u16::MAX)).contains(&idx) {
        Some(idx as u16)
    } else {
        None
    }
}

fn named_index_assign(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    owner: Value,
    list_key: &str,
    prefix: &str,
    name: &str,
) -> Option<u16> {
    if let Some(idx) = named_index_lookup(vm, host, owner, prefix, name) {
        return Some(idx);
    }
    let arr = named_list_array(vm, host, owner, list_key);
    let len = js_array_len(vm, host, arr);
    if len > u32::from(u16::MAX) {
        return None;
    }
    let val = str_value(vm, name);
    let _ = wind::vm::set_element(vm, host, arr, Value::from_i32(len as i32), val, false);
    let idx = len as u16;
    let key = format!("{prefix}{name}");
    set_internal(vm, host, owner, &key, Value::from_i32(i32::from(idx)));
    Some(idx)
}

fn named_list_names(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, owner: Value, list_key: &str) -> Vec<String> {
    let arr = named_list_array(vm, host, owner, list_key);
    let len = js_array_len(vm, host, arr);
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        let Ok(v) = wind::vm::get_element(vm, host, arr, Value::from_i32(i as i32)) else {
            continue;
        };
        if v.is_string() {
            out.push(with_js_str(vm, v, |s| s.to_owned()));
        }
    }
    out
}

fn named_list_name_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    owner: Value,
    list_key: &str,
    magic: u16,
) -> Option<String> {
    let arr = get_internal(vm, host, owner, list_key)?;
    if !arr.is_object() {
        return None;
    }
    let v = wind::vm::get_element(vm, host, arr, Value::from_i32(i32::from(magic))).ok()?;
    if !v.is_string() {
        return None;
    }
    Some(with_js_str(vm, v, |s| s.to_owned()))
}

fn collection_length_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    collection_refresh_if_stale(vm, host, this)?;
    let v = get_symbol_prop(vm, host, this, "__ks_col_len");
    if v.is_undefined() || v.is_null() {
        Ok(Value::from_i32(0))
    } else {
        Ok(v)
    }
}

fn make_collection_object(vm: &mut Vm, collection: bool) -> Value {
    let proto = with_state(|s| {
        if collection {
            s.protos.html_collection
        } else {
            s.protos.node_list
        }
    });
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    Value::from_object(id)
}

fn is_array_index_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_digit())
        && name
            .parse::<u32>()
            .is_ok_and(|n| n.to_string().as_str() == name)
}

fn collection_getter_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    cache_key: &str,
    idx: u16,
    func: MagicNativeFnPtr,
) -> Value {
    let atom = vm.intern(cache_key);
    let existing = vm
        .global_binding(atom)
        .map(|b| b.value)
        .filter(|v| v.is_object());
    let arr = match existing {
        Some(v) => v,
        None => {
            let v = make_js_array(vm, host, &[], None);
            vm.declare_global(atom, v, true);
            v
        }
    };
    if let Ok(v) = wind::vm::get_element(vm, host, arr, Value::from_i32(i32::from(idx)))
        && !v.is_undefined()
    {
        return v;
    }
    let name_atom = vm.intern(&idx.to_string());
    let getter = vm.register_magic_native(name_atom, func, idx);
    let _ = wind::vm::set_element(vm, host, arr, Value::from_i32(i32::from(idx)), getter, false);
    getter
}

fn define_collection_index_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    idx: u16,
    enumerable: bool,
) {
    let getter = collection_getter_value(vm, host, "__ks_col_idx_getters", idx, collection_index_get);
    let key = Value::from_i32(i32::from(idx));
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(getter),
        set: None,
        enumerable: Some(enumerable),
        configurable: Some(true),
    };
    let _ = wind::vm::define_own_property(vm, host, obj, key, &desc);
}

fn collection_index_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    collection_refresh_if_stale(vm, host, this)?;
    if let Some(items) = get_internal(vm, host, this, "__ks_col_items")
        && items.is_object()
    {
        return wind::vm::get_element(vm, host, items, Value::from_i32(i32::from(magic)));
    }
    Ok(Value::UNDEFINED)
}

fn collection_named_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    collection_refresh_if_stale(vm, host, this)?;
    let Some(name) = named_list_name_at(vm, host, this, "__ks_col_named_list", magic) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(items) = get_internal(vm, host, this, "__ks_col_items") else {
        return Ok(Value::UNDEFINED);
    };
    if !items.is_object() {
        return Ok(Value::UNDEFINED);
    }
    let len = js_array_len(vm, host, items);
    for i in 0..len {
        let item = wind::vm::get_element(vm, host, items, Value::from_i32(i as i32))?;
        let Some(node) = WaveWindState::unwrap_node(vm, item) else {
            continue;
        };
        if attr_string(vm, node, "id").as_deref() == Some(name.as_str()) {
            return Ok(item);
        }
        if attr_string(vm, node, "name").as_deref() == Some(name.as_str()) {
            return Ok(item);
        }
    }
    Ok(Value::UNDEFINED)
}

fn refresh_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    nodes: &[NodeId],
    named: bool,
) -> Result<(), JsError> {
    if obj.as_object().is_none() {
        return Ok(());
    }
    let old_len = get_symbol_prop(vm, host, obj, "__ks_col_len")
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize;
    let len = nodes.len();
    let items: Vec<Value> = nodes.iter().map(|&n| wrap_node(vm, n)).collect();
    let items_arr = make_js_array(vm, host, &items, None);
    set_internal(vm, host, obj, "__ks_col_items", items_arr);
    let accessor_len = len.min(usize::from(COLLECTION_PROTO_INDEX_COUNT));
    for i in 0..accessor_len {
        define_collection_index_accessor(vm, host, obj, i as u16, true);
    }
    for i in accessor_len..len {
        let key = Value::from_i32(i as i32);
        let desc = PropDesc::data(items[i], false, true, true);
        let _ = wind::vm::define_own_property(vm, host, obj, key, &desc)?;
    }
    let max_old = old_len.max(len);
    for i in len..max_old {
        let key = Value::from_i32(i as i32);
        let _ = wind::vm::delete_element(vm, host, obj, key);
    }
    let len_val = Value::from_i32(len as i32);
    set_symbol_prop(vm, host, obj, "__ks_col_len", len_val);

    let old_names_val = get_symbol_prop(vm, host, obj, "__ks_col_names");
    let old_names_str = if old_names_val.is_string() {
        with_js_str(vm, old_names_val, |s| s.to_owned())
    } else {
        String::new()
    };
    let old_names = split_names(&old_names_str);
    let mut new_names: Vec<String> = Vec::new();
    if named {
        for &node in nodes {
            let mut candidates: Vec<String> = Vec::new();
            if let Some(id) = attr_string(vm, node, "id")
                && !id.is_empty()
            {
                candidates.push(id);
            }
            if let Some(name) = attr_string(vm, node, "name")
                && !name.is_empty()
            {
                candidates.push(name);
            }
            for name in candidates {
                if is_array_index_name(&name) || new_names.contains(&name) {
                    continue;
                }
                new_names.push(name);
            }
        }
    }
    for name in &old_names {
        if !new_names.contains(name) {
            let atom = vm.intern(name);
            let _ = wind::vm::delete_property(vm, host, obj, atom);
        }
    }
    for name in &new_names {
        let atom = vm.intern(name);
        if wind::vm::has_property(vm, host, obj, atom).unwrap_or(false) {
            continue;
        }
        let Some(idx) = named_index_assign(vm, host, obj, "__ks_col_named_list", "__ks_col_nm_", name) else {
            continue;
        };
        let getter = collection_getter_value(vm, host, "__ks_col_name_getters", idx, collection_named_get);
        let key = intern_js_str(vm, name);
        let desc = PropDesc {
            value: None,
            writable: None,
            get: Some(getter),
            set: None,
            enumerable: Some(false),
            configurable: Some(true),
        };
        let _ = wind::vm::define_own_property(vm, host, obj, key, &desc);
    }
    let names_str = new_names.join(&NAMED_SEP.to_string());
    let names_val = str_value(vm, &names_str);
    set_symbol_prop(vm, host, obj, "__ks_col_names", names_val);
    Ok(())
}

fn collection_nodes(vm: &Vm, root: NodeId, kind: &str) -> Vec<NodeId> {
    if let Some(name) = kind.strip_prefix("byname:") {
        return html_elements_with_name(vm, root, name);
    }
    match kind {
        "forms" => html_elements_by_tag(vm, root, &["form"]),
        "embeds" => html_elements_by_tag(vm, root, &["embed"]),
        "images" => html_elements_by_tag(vm, root, &["img"]),
        "scripts" => html_elements_by_tag(vm, root, &["script"]),
        "links" => html_elements_by_tag(vm, root, &["a", "area"])
            .into_iter()
            .filter(|&n| attr_exists(vm, n, "href"))
            .collect(),
        _ => Vec::new(),
    }
}

fn collection_refresh_if_stale(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<(), JsError> {
    let Some(kind_val) = get_internal(vm, host, this, "__ks_col_kind") else {
        return Ok(());
    };
    if !kind_val.is_string() {
        return Ok(());
    }
    let stored = get_internal(vm, host, this, "__ks_col_epoch")
        .and_then(|v| v.as_f64())
        .unwrap_or(-1.0);
    let current = current_dom_epoch() as f64;
    if stored == current {
        return Ok(());
    }
    let kind = with_js_str(vm, kind_val, |s| s.to_owned());
    let root_raw = get_internal(vm, host, this, "__ks_col_root")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as u32;
    let root = NodeId::from_raw(root_raw)
        .unwrap_or_else(|| with_state(|s| s.page.document_root()));
    let named = get_internal(vm, host, this, "__ks_col_named").is_some_and(|v| bool_of(vm, v));
    let nodes = collection_nodes(vm, root, &kind);
    refresh_collection(vm, host, this, &nodes, named)?;
    set_internal(vm, host, this, "__ks_col_epoch", Value::from_number(current));
    Ok(())
}

fn html_elements_by_tag(vm: &Vm, root: NodeId, tags: &[&str]) -> Vec<NodeId> {
    let all = with_state(|s| s.page.get_elements_by_tag_name(root, "*"));
    all.into_iter()
        .filter(|&node| {
            if !is_html_element(vm, node) {
                return false;
            }
            let tag = local_name_string(vm, node).unwrap_or_default();
            tags.contains(&tag.as_str())
        })
        .collect()
}

fn html_elements_with_name(vm: &Vm, root: NodeId, name: &str) -> Vec<NodeId> {
    let all = with_state(|s| s.page.get_elements_by_tag_name(root, "*"));
    all.into_iter()
        .filter(|&node| {
            is_html_element(vm, node)
                && attr_string(vm, node, "name").as_deref() == Some(name)
        })
        .collect()
}

fn is_in_main_document(vm: &Vm, node: NodeId) -> bool {
    with_state(|s| s.page.get_root_node(node) == s.page.document_root())
}

fn named_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    nodes: &[NodeId],
    iframe_content_window_only: bool,
    via_name: bool,
) -> Value {
    if nodes.len() == 1 {
        let node = nodes[0];
        let is_iframe = is_html_element(vm, node)
            && local_name_string(vm, node).as_deref() == Some("iframe");
        if is_iframe && (iframe_content_window_only || via_name) {
            let val = wrap_node(vm, node);
            if let Ok(win) = iframe_content_window(vm, host, val, &[]) {
                return win;
            }
        }
        return wrap_node(vm, node);
    }
    let wrapped: Vec<Value> = nodes.iter().map(|&n| wrap_node(vm, n)).collect();
    let proto = with_state(|s| s.protos.html_collection);
    let items = wrapped;
    make_js_array(vm, host, &items, proto)
}

fn resolve_window_named_nodes(vm: &Vm, name: &str) -> (Vec<NodeId>, bool) {
    let root = with_state(|s| s.page.document_root());
    let all = with_state(|s| s.page.get_elements_by_tag_name(root, "*"));
    let mut nodes = Vec::new();
    let mut via_name = false;
    for node in all {
        let ns = with_state(|s| s.page.namespace(node));
        let is_html = ns.is_some_and(|n| n.is_html());
        let is_svg = ns.is_some_and(|n| n.is_svg());
        if !is_html && !is_svg {
            continue;
        }
        let mut matched = false;
        if attr_string(vm, node, "id").as_deref() == Some(name) {
            matched = true;
        }
        if is_html {
            let tag = local_name_string(vm, node).unwrap_or_default();
            if matches!(tag.as_str(), "embed" | "form" | "img" | "object" | "iframe")
                && attr_string(vm, node, "name").as_deref() == Some(name)
            {
                matched = true;
                via_name = true;
            }
        }
        if matched {
            nodes.push(node);
        }
    }
    (nodes, via_name)
}

fn resolve_doc_named_nodes(vm: &Vm, name: &str) -> Vec<NodeId> {
    let root = with_state(|s| s.page.document_root());
    let all = with_state(|s| s.page.get_elements_by_tag_name(root, "*"));
    let mut nodes = Vec::new();
    for node in all {
        if !is_html_element(vm, node) {
            continue;
        }
        let tag = local_name_string(vm, node).unwrap_or_default();
        let name_attr = attr_string(vm, node, "name").filter(|s| !s.is_empty());
        let id_attr = attr_string(vm, node, "id").filter(|s| !s.is_empty());
        let mut matched = false;
        if let Some(n) = &name_attr
            && n == name
            && matches!(tag.as_str(), "embed" | "form" | "img" | "object" | "iframe")
        {
            matched = true;
        }
        if let Some(i) = &id_attr
            && i == name
            && (tag == "object" || (tag == "img" && name_attr.is_some()))
        {
            matched = true;
        }
        if matched {
            nodes.push(node);
        }
    }
    nodes
}

fn install_named_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
    getter_fn: MagicNativeFnPtr,
    setter_fn: MagicNativeFnPtr,
    idx: u16,
) {
    let atom = vm.intern(name);
    let getter = vm.register_magic_native(atom, getter_fn, idx);
    let setter = vm.register_magic_native(atom, setter_fn, idx);
    let key = intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(getter),
        set: Some(setter),
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = wind::vm::define_own_property(vm, host, target, key, &desc);
}

fn ensure_named_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc_val: Value,
    name: &str,
    window: bool,
) {
    if name.is_empty() {
        return;
    }
    let list_key: &str;
    let prefix: &str;
    let target: Value;
    let getter_fn: MagicNativeFnPtr;
    let setter_fn: MagicNativeFnPtr;
    if window {
        let Some(global) = vm.global_object else {
            return;
        };
        list_key = "__ks_win_named_list";
        prefix = "__ks_win_nm_";
        target = Value::from_object(global);
        getter_fn = named_window_prop_getter;
        setter_fn = named_window_prop_setter;
    } else {
        list_key = "__ks_doc_named_list";
        prefix = "__ks_doc_nm_";
        target = doc_val;
        getter_fn = named_doc_prop_getter;
        setter_fn = named_doc_prop_setter;
    }
    let atom = vm.intern(name);
    if let Some(idx) = named_index_lookup(vm, host, doc_val, prefix, name) {
        if wind::vm::has_property(vm, host, target, atom).unwrap_or(false) {
            return;
        }
        install_named_getter(vm, host, target, name, getter_fn, setter_fn, idx);
        return;
    }
    if window && vm.global_binding(atom).is_some() {
        return;
    }
    if wind::vm::has_property(vm, host, target, atom).unwrap_or(false) {
        return;
    }
    let Some(idx) = named_index_assign(vm, host, doc_val, list_key, prefix, name) else {
        return;
    };
    install_named_getter(vm, host, target, name, getter_fn, setter_fn, idx);
}

fn remove_named_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc_val: Value,
    name: &str,
    window: bool,
) {
    let prefix = if window {
        "__ks_win_nm_"
    } else {
        "__ks_doc_nm_"
    };
    if named_index_lookup(vm, host, doc_val, prefix, name).is_none() {
        return;
    }
    let target = if window {
        let Some(global) = vm.global_object else {
            return;
        };
        Value::from_object(global)
    } else {
        doc_val
    };
    let atom = vm.intern(name);
    let _ = wind::vm::delete_property(vm, host, target, atom);
    if window {
        vm.remove_binding(atom);
    }
}

fn named_window_prop_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let doc_val = wrap_node(vm, with_state(|s| s.page.document_root()));
    let Some(name) = named_list_name_at(vm, host, doc_val, "__ks_win_named_list", magic) else {
        return Ok(Value::UNDEFINED);
    };
    let (nodes, via_name) = resolve_window_named_nodes(vm, &name);
    if nodes.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    Ok(named_value(vm, host, &nodes, false, via_name))
}

fn named_window_prop_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let val = arg(args, 0);
    let doc_val = wrap_node(vm, with_state(|s| s.page.document_root()));
    if let Some(name) = named_list_name_at(vm, host, doc_val, "__ks_win_named_list", magic)
        && let Some(global) = vm.global_object
    {
        let key = intern_js_str(vm, &name);
        let desc = PropDesc::data(val, true, true, true);
        let _ = wind::vm::define_own_property(vm, host, Value::from_object(global), key, &desc);
    }
    Ok(Value::UNDEFINED)
}

fn named_doc_prop_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let doc_val = wrap_node(vm, with_state(|s| s.page.document_root()));
    let Some(name) = named_list_name_at(vm, host, doc_val, "__ks_doc_named_list", magic) else {
        return Ok(Value::UNDEFINED);
    };
    let nodes = resolve_doc_named_nodes(vm, &name);
    if nodes.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    Ok(named_value(vm, host, &nodes, true, true))
}

fn named_doc_prop_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let val = arg(args, 0);
    let doc_val = wrap_node(vm, with_state(|s| s.page.document_root()));
    if let Some(name) = named_list_name_at(vm, host, doc_val, "__ks_doc_named_list", magic) {
        let key = intern_js_str(vm, &name);
        let target = if this.is_object() { this } else { doc_val };
        let desc = PropDesc::data(val, true, true, true);
        let _ = wind::vm::define_own_property(vm, host, target, key, &desc);
    }
    Ok(Value::UNDEFINED)
}

fn register_named_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc_val: Value,
    node: NodeId,
) {
    let id = attr_string(vm, node, "id").filter(|s| !s.is_empty());
    let name_attr = attr_string(vm, node, "name").filter(|s| !s.is_empty());
    if id.is_none() && name_attr.is_none() {
        return;
    }
    let ns = with_state(|s| s.page.namespace(node));
    let is_html = ns.is_some_and(|n| n.is_html());
    let is_svg = ns.is_some_and(|n| n.is_svg());
    if !is_html && !is_svg {
        return;
    }
    let tag = local_name_string(vm, node).unwrap_or_default();
    if let Some(id) = id {
        ensure_named_getter(vm, host, doc_val, &id, true);
        if is_html && (tag == "object" || (tag == "img" && name_attr.is_some())) {
            ensure_named_getter(vm, host, doc_val, &id, false);
        }
    }
    if is_html
        && let Some(name) = name_attr
        && matches!(tag.as_str(), "embed" | "form" | "img" | "object" | "iframe")
    {
        ensure_named_getter(vm, host, doc_val, &name, true);
        ensure_named_getter(vm, host, doc_val, &name, false);
    }
}

fn register_named_subtree(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, root: NodeId) {
    if !is_in_main_document(vm, root) {
        return;
    }
    let main_root = with_state(|s| s.page.document_root());
    let doc_val = wrap_node(vm, main_root);
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        register_named_node(vm, host, doc_val, node);
        let mut child = first_child_of(vm, node);
        while let Some(c) = child {
            stack.push(c);
            child = next_sibling_of(vm, c);
        }
    }
}

fn collect_subtree_names(vm: &Vm, root: NodeId) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let Some(id) = attr_string(vm, node, "id").filter(|s| !s.is_empty())
            && !names.contains(&id)
        {
            names.push(id);
        }
        if let Some(name) = attr_string(vm, node, "name").filter(|s| !s.is_empty())
            && !names.contains(&name)
        {
            names.push(name);
        }
        let mut child = first_child_of(vm, node);
        while let Some(c) = child {
            stack.push(c);
            child = next_sibling_of(vm, c);
        }
    }
    names
}

fn unregister_named_subtree(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, root: NodeId) {
    let names = collect_subtree_names(vm, root);
    if names.is_empty() {
        return;
    }
    let main_root = with_state(|s| s.page.document_root());
    let doc_val = wrap_node(vm, main_root);
    for name in names {
        if resolve_window_named_nodes(vm, &name).0.is_empty() {
            remove_named_getter(vm, host, doc_val, &name, true);
        }
        if resolve_doc_named_nodes(vm, &name).is_empty() {
            remove_named_getter(vm, host, doc_val, &name, false);
        }
    }
}

fn sync_named_after_attr(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    if !is_in_main_document(vm, node) {
        return;
    }
    let main_root = with_state(|s| s.page.document_root());
    let doc_val = wrap_node(vm, main_root);
    register_named_node(vm, host, doc_val, node);
}

/// Syncs Document/Window named properties and live collections from the current DOM.
/// Call after parsing a page (before running its scripts) to expose ids/names from the first line.
pub fn sync_named_properties(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let main_root = with_state(|s| s.page.document_root());
    let doc_val = wrap_node(vm, main_root);
    let dom_exc = global_value(vm, host, "DOMException");
    ensure_ctor_name(vm, host, dom_exc, "DOMException");
    let mut win_names: Vec<String> = Vec::new();
    let mut win_seen: rustc_hash::FxHashSet<String> = Default::default();
    let mut doc_names: Vec<String> = Vec::new();
    let mut doc_seen: rustc_hash::FxHashSet<String> = Default::default();
    let all = with_state(|s| s.page.get_elements_by_tag_name(main_root, "*"));
    for node in all {
        let ns = with_state(|s| s.page.namespace(node));
        let is_html = ns.is_some_and(|n| n.is_html());
        let is_svg = ns.is_some_and(|n| n.is_svg());
        if !is_html && !is_svg {
            continue;
        }
        let tag = local_name_string(vm, node).unwrap_or_default();
        let id = attr_string(vm, node, "id").filter(|s| !s.is_empty());
        let name_attr = attr_string(vm, node, "name").filter(|s| !s.is_empty());
        if let Some(id) = id {
            if win_seen.insert(id.clone()) {
                win_names.push(id.clone());
            }
            if is_html
                && (tag == "object" || (tag == "img" && name_attr.is_some()))
                && doc_seen.insert(id.clone())
            {
                doc_names.push(id);
            }
        }
        if is_html
            && let Some(name) = name_attr
            && matches!(tag.as_str(), "embed" | "form" | "img" | "object" | "iframe")
        {
            if win_seen.insert(name.clone()) {
                win_names.push(name.clone());
            }
            if doc_seen.insert(name.clone()) {
                doc_names.push(name);
            }
        }
    }
    let old_doc = named_list_names(vm, host, doc_val, "__ks_doc_named_list");
    for name in old_doc {
        if !doc_seen.contains(&name) {
            remove_named_getter(vm, host, doc_val, &name, false);
        }
    }
    for name in &doc_names {
        ensure_named_getter(vm, host, doc_val, name, false);
    }
    let old_win = named_list_names(vm, host, doc_val, "__ks_win_named_list");
    for name in old_win {
        if !win_seen.contains(&name) {
            remove_named_getter(vm, host, doc_val, &name, true);
        }
    }
    for name in &win_names {
        ensure_named_getter(vm, host, doc_val, name, true);
    }
    bump_dom_epoch();
    set_internal(vm, host, doc_val, "__ks_named_synced", Value::TRUE);
    let dirty_atom = vm.intern("__ks_named_dirty");
    let _ = wind::vm::delete_property(vm, host, doc_val, dirty_atom);
}

fn dom_rect_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, name: &str) -> f64 {
    get_prop(vm, host, this, name)
        .ok()
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0)
}

fn dom_rect_x(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "x")))
}
fn dom_rect_y(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "y")))
}
fn dom_rect_width(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "width")))
}
fn dom_rect_height(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "height")))
}
fn dom_rect_top(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "y")))
}
fn dom_rect_left(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "x")))
}
fn dom_rect_right(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let x = dom_rect_get(vm, host, this, "x");
    let w = dom_rect_get(vm, host, this, "width");
    Ok(Value::from_number(x + w))
}
fn dom_rect_bottom(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let y = dom_rect_get(vm, host, this, "y");
    let h = dom_rect_get(vm, host, this, "height");
    Ok(Value::from_number(y + h))
}

fn dom_rect_to_json(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let x = dom_rect_get(vm, host, this, "x");
    let y = dom_rect_get(vm, host, this, "y");
    let w = dom_rect_get(vm, host, this, "width");
    let h = dom_rect_get(vm, host, this, "height");
    Ok(make_plain_object(
        vm,
        host,
        &[
            ("x", Value::from_number(x)),
            ("y", Value::from_number(y)),
            ("width", Value::from_number(w)),
            ("height", Value::from_number(h)),
            ("top", Value::from_number(y)),
            ("left", Value::from_number(x)),
            ("right", Value::from_number(x + w)),
            ("bottom", Value::from_number(y + h)),
        ],
    ))
}

fn dom_rect_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = if args.first().is_some_and(|v| !v.is_undefined()) {
        arg_f64(vm, host, args, 0)
    } else {
        0.0
    };
    let y = if args.get(1).is_some_and(|v| !v.is_undefined()) {
        arg_f64(vm, host, args, 1)
    } else {
        0.0
    };
    let w = if args.get(2).is_some_and(|v| !v.is_undefined()) {
        arg_f64(vm, host, args, 2)
    } else {
        0.0
    };
    let h = if args.get(3).is_some_and(|v| !v.is_undefined()) {
        arg_f64(vm, host, args, 3)
    } else {
        0.0
    };
    Ok(make_dom_rect(vm, host, x, y, w, h))
}

// ---------------------------------------------------------------------------
// Element
// ---------------------------------------------------------------------------

fn element_tag_name(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (local, is_html) = with_state(|s| {
        let local = s
            .page
            .local_name(node)
            .cloned()
            .unwrap_or_else(|| LocalName::from(""));
        let is_html = s.page.namespace(node).is_some_and(|n| n.is_html());
        (local, is_html)
    });
    let value = with_state_mut(|s| {
        let id = s.strings.intern_local_name(vm, local);
        if is_html {
            s.strings.upper_js(id)
        } else {
            s.strings.lower_js(id)
        }
    });
    Ok(value)
}

fn element_local_name(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (local, _) = with_state(|s| {
        let local = s
            .page
            .local_name(node)
            .cloned()
            .unwrap_or_else(|| LocalName::from(""));
        let is_html = s.page.namespace(node).is_some_and(|n| n.is_html());
        (local, is_html)
    });
    let value = with_state_mut(|s| {
        let id = s.strings.intern_local_name(vm, local);
        s.strings.lower_js(id)
    });
    Ok(value)
}

fn element_namespace_uri(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns = with_state(|s| s.page.doc.element_namespace(node));
    let value = match ns {
        Some(ns) if ns.is_empty() => Value::NULL,
        Some(ns) => str_value(vm, &ns.to_string()),
        None => Value::NULL,
    };
    Ok(value)
}

fn element_prefix(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let prefix = with_state(|s| {
        s.page
            .doc
            .element(node)
            .and_then(|el| el.prefix().map(|p| p.to_string()))
    });
    match prefix {
        Some(p) => Ok(str_value(vm, &p)),
        None => Ok(Value::NULL),
    }
}

fn element_attributes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let attrs = with_state(|s| {
        let mut out = Vec::new();
        if let Some(el) = s.page.doc.element(node) {
            let pool = s.page.doc.attr_pool();
            let strings = s.page.doc.strings();
            let list = el.attrs(pool);
            for rel in 0..list.len() {
                let attr = &list[rel];
                let slot = el.attr_start + rel as u32;
                let prefix = pool.prefix(slot).map(|p| p.to_string()).filter(|p| !p.is_empty());
                let name = match &prefix {
                    Some(prefix) => format!("{prefix}:{}", attr.local),
                    None => attr.local.to_string(),
                };
                let ns_uri = match attr.ns {
                    NamespaceId::Custom => pool.custom_attr_ns(slot).map(|n| n.to_string()),
                    other => namespace_uri_for(other),
                };
                out.push((
                    name,
                    strings.get(attr.value).to_owned(),
                    attr.local.to_string(),
                    ns_uri,
                    prefix,
                ));
            }
        }
        out
    });
    let attr_proto = global_proto(vm, host, "Attr");
    let mut items = Vec::with_capacity(attrs.len());
    for (name, value, local, ns_uri, prefix) in attrs {
        let name_v = str_value(vm, &name);
        let value_v = str_value(vm, &value);
        let local_v = str_value(vm, &local);
        let ns_v = match ns_uri {
            Some(s) => str_value(vm, &s),
            None => Value::NULL,
        };
        let prefix_v = match prefix {
            Some(p) => str_value(vm, &p),
            None => Value::NULL,
        };
        let obj = make_plain_object_with_proto(
            vm,
            host,
            attr_proto,
            &[
                ("name", name_v),
                ("value", value_v),
                ("nodeValue", value_v),
                ("textContent", value_v),
                ("localName", local_v),
                ("namespaceURI", ns_v),
                ("prefix", prefix_v),
                ("ownerElement", this),
                ("specified", Value::TRUE),
                ("nodeType", Value::from_i32(2)),
                ("nodeName", name_v),
            ],
        );
        items.push(obj);
    }
    Ok(make_js_array(vm, host, &items, None))
}

fn element_inner_html(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let html = with_state(|s| s.page.inner_html(node));
    Ok(str_value(vm, &html))
}

fn element_inner_html_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let html = str_of(vm, host, arg(args, 0));
    let old_children = node_children(vm, node);
    let ok = with_state_mut(|s| s.page.set_inner_html(node, &html));
    if ok {
        bump_dom_epoch();
        let new_children = node_children(vm, node);
        ext_notify_child_list(node, &new_children, &old_children, None, None);
        for &child in &new_children {
            on_subtree_connected(vm, child);
            if is_in_main_document(vm, node) {
                register_named_subtree(vm, host, child);
            }
        }
        if is_in_main_document(vm, node) {
            for &child in &old_children {
                unregister_named_subtree(vm, host, child);
            }
        }
    }
    Ok(Value::UNDEFINED)
}

fn element_outer_html(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let html = with_state(|s| s.page.outer_html(node));
    Ok(str_value(vm, &html))
}

fn element_class_list(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(ext_class_list(vm, host, node))
}

fn element_children(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let children = element_children_of(vm, node);
    Ok(node_list_value(vm, host, children, true))
}

fn element_child_element_count(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let count = element_children_of(vm, node).len();
    Ok(Value::from_u32(count as u32))
}

fn element_first_element_child(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let child = with_state(|s| s.page.first_element_child(node));
    Ok(wrap_opt(vm, child))
}

fn element_last_element_child(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let child = with_state(|s| s.page.last_element_child(node));
    Ok(wrap_opt(vm, child))
}

fn element_next_element_sibling(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, next_element_sibling_of(vm, node)))
}

fn element_prev_element_sibling(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, prev_element_sibling_of(vm, node)))
}

macro_rules! attr_string_getter {
    ($fn_name:ident, $attr:literal) => {
        fn $fn_name(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(attr_reflect_get(vm, node, $attr))
        }
    };
}

macro_rules! attr_string_setter {
    ($fn_name:ident, $attr:literal) => {
        fn $fn_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            let value = str_of(vm, host, arg(args, 0));
            set_attr_raw(vm, node, $attr, &value);
            if $attr == "id" || $attr == "name" {
                sync_named_after_attr(vm, host, node);
            }
            Ok(Value::UNDEFINED)
        }
    };
}

macro_rules! bool_attr_getter {
    ($fn_name:ident, $attr:literal) => {
        fn $fn_name(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(if attr_bool(vm, node, $attr) { Value::TRUE } else { Value::FALSE })
        }
    };
}

macro_rules! bool_attr_setter {
    ($fn_name:ident, $attr:literal) => {
        fn $fn_name(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            let on = arg_bool(vm, args, 0);
            set_bool_attr(vm, node, $attr, on);
            Ok(Value::UNDEFINED)
        }
    };
}

attr_string_getter!(element_id_get, "id");
attr_string_setter!(element_id_set, "id");
attr_string_getter!(element_class_name_get, "class");
attr_string_setter!(element_class_name_set, "class");
attr_string_getter!(element_slot_get, "slot");
attr_string_setter!(element_slot_set, "slot");

fn element_scroll_metrics(vm: &mut Vm, node: NodeId) -> Option<wave_layout::query::ScrollMetrics> {
    with_state_mut(|s| s.page.scroll_metrics(node))
}

fn element_bounding_rect(vm: &mut Vm, node: NodeId) -> (f32, f32, f32, f32) {
    let rect = with_state_mut(|s| s.page.bounding_client_rect(node));
    (rect.x, rect.y, rect.width, rect.height)
}

fn element_client_width(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = if let Some(m) = element_scroll_metrics(vm, node) {
        m.client_width
    } else {
        element_bounding_rect(vm, node).2
    };
    Ok(Value::from_number(f64::from(value)))
}

fn element_client_height(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = if let Some(m) = element_scroll_metrics(vm, node) {
        m.client_height
    } else {
        element_bounding_rect(vm, node).3
    };
    Ok(Value::from_number(f64::from(value)))
}

fn element_client_top(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::from_number(0.0))
}

fn element_client_left(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::from_number(0.0))
}

fn element_scroll_width(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = if let Some(m) = element_scroll_metrics(vm, node) {
        m.scroll_width.max(m.client_width)
    } else {
        element_bounding_rect(vm, node).2
    };
    Ok(Value::from_number(f64::from(value)))
}

fn element_scroll_height(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = if let Some(m) = element_scroll_metrics(vm, node) {
        m.scroll_height.max(m.client_height)
    } else {
        element_bounding_rect(vm, node).3
    };
    Ok(Value::from_number(f64::from(value)))
}

fn element_scroll_top_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if let Some(v) = get_internal(vm, host, this, "__ks_scroll_top") {
        return Ok(v);
    }
    let node = this_node(vm, this)?;
    if matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node) {
        let y = with_state(|s| s.scroll_y);
        return Ok(Value::from_number(y));
    }
    let y = element_scroll_metrics(vm, node).map(|m| m.scroll_top).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(y)))
}

fn element_scroll_top_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = arg_f64(vm, host, args, 0).max(0.0);
    let node = this_node(vm, this)?;
    if matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node) {
        let x = with_state(|s| s.scroll_x);
        with_state_mut(|s| {
            s.scroll_y = value;
            s.page.layout.set_page_scroll(x as f32, value as f32);
            s.page.mark_mutated();
        });
    } else {
        set_internal(vm, host, this, "__ks_scroll_top", Value::from_number(value));
    }
    Ok(Value::UNDEFINED)
}

fn element_scroll_left_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if let Some(v) = get_internal(vm, host, this, "__ks_scroll_left") {
        return Ok(v);
    }
    let node = this_node(vm, this)?;
    if matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node) {
        let x = with_state(|s| s.scroll_x);
        return Ok(Value::from_number(x));
    }
    let x = element_scroll_metrics(vm, node).map(|m| m.scroll_left).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(x)))
}

fn element_scroll_left_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = arg_f64(vm, host, args, 0).max(0.0);
    let node = this_node(vm, this)?;
    if matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node) {
        let y = with_state(|s| s.scroll_y);
        with_state_mut(|s| {
            s.scroll_x = value;
            s.page.layout.set_page_scroll(value as f32, y as f32);
            s.page.mark_mutated();
        });
    } else {
        set_internal(vm, host, this, "__ks_scroll_left", Value::from_number(value));
    }
    Ok(Value::UNDEFINED)
}

fn attr_local_name_for(_vm: &mut Vm, node: NodeId, raw: &str) -> LocalName {
    let is_html = with_state(|s| s.page.namespace(node).is_some_and(|ns| ns.is_html()));
    if is_html {
        LocalName::from(raw.to_ascii_lowercase())
    } else {
        LocalName::from(raw)
    }
}

fn resolve_local_name(vm: &mut Vm, node: NodeId, value: Value) -> LocalName {
    let is_html = with_state(|s| s.page.namespace(node).is_some_and(|ns| ns.is_html()));
    if is_html {
        let id = with_state_mut(|s| s.strings.resolve_name_lower(vm, value));
        return with_state(|s| s.strings.local_name_of(id).clone());
    }
    let raw = with_js_str(vm, value, |s| s.to_owned());
    LocalName::from(raw.as_str())
}

fn element_get_attribute(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    let local = resolve_local_name(vm, node, value);
    let found = with_state_mut(|s| {
        if let Some((raw, text)) = s.page.get_attribute(node, &local) {
            Some(s.strings.js_for_wave_interned(vm, raw, text))
        } else {
            None
        }
    });
    let _ = host;
    Ok(found.unwrap_or(Value::NULL))
}

fn element_set_attribute(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    let local = resolve_local_name(vm, node, value);
    let text = str_of(vm, host, arg(args, 1));
    let attr_name = local.to_string();
    let old = with_state_mut(|s| {
        let old = s.page.get_attribute(node, &local).map(|(_, v)| v.to_owned());
        s.page.set_attribute(node, local, &text);
        old
    });
    bump_dom_epoch();
    ext_notify_attribute(node, &attr_name, old);
    if attr_name.eq_ignore_ascii_case("id") || attr_name.eq_ignore_ascii_case("name") {
        sync_named_after_attr(vm, host, node);
    }
    Ok(Value::UNDEFINED)
}

fn element_remove_attribute(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let local = resolve_local_name(vm, node, arg(args, 0));
    let attr_name = local.to_string();
    let (removed, old) = with_state_mut(|s| {
        let old = s.page.get_attribute(node, &local).map(|(_, v)| v.to_owned());
        let removed = s.page.remove_attribute(node, &local);
        (removed, old)
    });
    if removed {
        bump_dom_epoch();
        ext_notify_attribute(node, &attr_name, old);
        if attr_name.eq_ignore_ascii_case("id") || attr_name.eq_ignore_ascii_case("name") {
            sync_named_after_attr(vm, host, node);
        }
    }
    Ok(Value::UNDEFINED)
}

fn element_has_attribute(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let local = resolve_local_name(vm, node, arg(args, 0));
    let has = with_state(|s| s.page.has_attribute(node, &local));
    Ok(if has { Value::TRUE } else { Value::FALSE })
}

fn element_toggle_attribute(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let local = resolve_local_name(vm, node, arg(args, 0));
    let attr_name = local.to_string();
    let force = args.get(1).filter(|v| !v.is_undefined()).map(|v| bool_of(vm, *v));
    let existed = with_state(|s| s.page.has_attribute(node, &local));
    let target = force.unwrap_or(!existed);
    if target != existed {
        if target {
            let value = if args.get(2).is_some_and(|v| !v.is_undefined()) {
                str_of(vm, host, arg(args, 2))
            } else {
                String::new()
            };
            with_state_mut(|s| {
                s.page.set_attribute(node, local, &value);
            });
            ext_notify_attribute(node, &attr_name, None);
        } else {
            let old = with_state_mut(|s| {
                let old = s.page.get_attribute(node, &local).map(|(_, v)| v.to_owned());
                s.page.remove_attribute(node, &local);
                old
            });
            ext_notify_attribute(node, &attr_name, old);
        }
        bump_dom_epoch();
        if attr_name.eq_ignore_ascii_case("id") || attr_name.eq_ignore_ascii_case("name") {
            sync_named_after_attr(vm, host, node);
        }
    }
    Ok(if target { Value::TRUE } else { Value::FALSE })
}

fn element_get_attribute_names(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let names = with_state(|s| s.page.attribute_names(node));
    let items: Vec<Value> = names.iter().map(|n| str_value(vm, n)).collect();
    let _ = host;
    Ok(make_js_array(vm, host, &items, None))
}

fn element_has_attributes(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let has = with_state(|s| {
        s.page
            .doc
            .element(node)
            .is_some_and(|el| !el.attrs(s.page.doc.attr_pool()).is_empty())
    });
    Ok(if has { Value::TRUE } else { Value::FALSE })
}

fn element_get_attribute_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let local = resolve_local_name(vm, node, arg(args, 0));
    let name = local.to_string();
    let value = with_state(|s| s.page.get_attribute(node, &local).map(|(_, v)| v.to_owned()));
    match value {
        Some(text) => {
            let name_v = str_value(vm, &name);
            let value_v = str_value(vm, &text);
            let local_v = str_value(vm, &name);
            let attr_proto = global_proto(vm, host, "Attr");
            let obj = make_plain_object_with_proto(
                vm,
                host,
                attr_proto,
                &[
                    ("name", name_v),
                    ("value", value_v),
                    ("nodeValue", value_v),
                    ("textContent", value_v),
                    ("localName", local_v),
                    ("namespaceURI", Value::NULL),
                    ("prefix", Value::NULL),
                    ("ownerElement", this),
                    ("specified", Value::TRUE),
                    ("nodeType", Value::from_i32(2)),
                    ("nodeName", name_v),
                ],
            );
            Ok(obj)
        }
        None => Ok(Value::NULL),
    }
}

fn namespace_uri_for(ns: NamespaceId) -> Option<String> {
    match ns {
        NamespaceId::Html => Some("http://www.w3.org/1999/xhtml".to_owned()),
        NamespaceId::Svg => Some("http://www.w3.org/2000/svg".to_owned()),
        NamespaceId::MathMl => Some("http://www.w3.org/1998/Math/MathML".to_owned()),
        NamespaceId::XLink => Some("http://www.w3.org/1999/xlink".to_owned()),
        NamespaceId::Xml => Some("http://www.w3.org/XML/1998/namespace".to_owned()),
        NamespaceId::Xmlns => Some("http://www.w3.org/2000/xmlns/".to_owned()),
        NamespaceId::None | NamespaceId::Custom => None,
    }
}

fn element_get_attribute_node_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns_uri = opt_str(vm, host, args, 0);
    let local_raw = arg_str(vm, host, args, 1);
    let local = attr_local_name_for(vm, node, &local_raw);
    let ns_id = ns_id_from_uri(ns_uri.as_deref());
    let is_html = with_state(|s| s.page.namespace(node).is_some_and(|ns| ns.is_html()));
    let found = with_state(|s| {
        let el = s.page.doc.element(node)?;
        let pool = s.page.doc.attr_pool();
        let strings = s.page.doc.strings();
        let attrs = el.attrs(pool);
        for rel in 0..attrs.len() {
            let entry = &attrs[rel];
            if entry.ns != ns_id {
                continue;
            }
            let local_matches = if is_html {
                let entry_local: &str = entry.local.as_ref();
                let wanted: &str = local.as_ref();
                entry_local.eq_ignore_ascii_case(wanted)
            } else {
                entry.local == local
            };
            if !local_matches {
                continue;
            }
            let slot = el.attr_start + rel as u32;
            let prefix = pool.prefix(slot).map(|p| p.to_string());
            let local_name = entry.local.to_string();
            let name = match &prefix {
                Some(p) => format!("{p}:{local_name}"),
                None => local_name.clone(),
            };
            let ns_uri = match entry.ns {
                NamespaceId::Custom => pool.custom_attr_ns(slot).map(|n| n.to_string()),
                other => namespace_uri_for(other),
            };
            return Some((
                name,
                local_name,
                ns_uri,
                prefix,
                strings.get(entry.value).to_owned(),
            ));
        }
        None
    });
    let Some((name, local_name, ns_uri, prefix, value)) = found else {
        return Ok(Value::NULL);
    };
    let name_v = str_value(vm, &name);
    let local_v = str_value(vm, &local_name);
    let value_v = str_value(vm, &value);
    let ns_v = match ns_uri {
        Some(s) => str_value(vm, &s),
        None => Value::NULL,
    };
    let prefix_v = match prefix {
        Some(p) => str_value(vm, &p),
        None => Value::NULL,
    };
    let attr_proto = global_proto(vm, host, "Attr");
    Ok(make_plain_object_with_proto(
        vm,
        host,
        attr_proto,
        &[
            ("name", name_v),
            ("nodeName", name_v),
            ("localName", local_v),
            ("value", value_v),
            ("nodeValue", value_v),
            ("textContent", value_v),
            ("namespaceURI", ns_v),
            ("prefix", prefix_v),
            ("specified", Value::TRUE),
            ("ownerElement", this),
            ("nodeType", Value::from_i32(2)),
        ],
    ))
}

fn ns_id_from_uri(uri: Option<&str>) -> NamespaceId {
    match uri {
        Some("http://www.w3.org/1999/xhtml") => NamespaceId::Html,
        Some("http://www.w3.org/2000/svg") => NamespaceId::Svg,
        Some("http://www.w3.org/1998/Math/MathML") => NamespaceId::MathMl,
        Some("http://www.w3.org/1999/xlink") => NamespaceId::XLink,
        Some("http://www.w3.org/XML/1998/namespace") => NamespaceId::Xml,
        Some("http://www.w3.org/2000/xmlns/") => NamespaceId::Xmlns,
        _ => NamespaceId::None,
    }
}

fn element_set_attribute_ns(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns_uri = opt_str(vm, host, args, 0);
    let qualified = arg_str(vm, host, args, 1);
    let value = str_of(vm, host, arg(args, 2));
    let (prefix, local_part) = match qualified.split_once(':') {
        Some((p, l)) => (Some(markup5ever::Prefix::from(p)), l.to_owned()),
        None => (None, qualified.clone()),
    };
    let local = attr_local_name_for(vm, node, &local_part);
    let ns_id = ns_id_from_uri(ns_uri.as_deref());
    let attr_name = qualified;
    let old = with_state_mut(|s| {
        let old = s
            .page
            .doc
            .attr_ns(node, ns_id, &local)
            .map(str::to_owned);
        s.page.set_attribute_ns(node, ns_id, local, prefix, &value);
        old
    });
    bump_dom_epoch();
    ext_notify_attribute(node, &attr_name, old);
    if local_part.eq_ignore_ascii_case("id") || local_part.eq_ignore_ascii_case("name") {
        sync_named_after_attr(vm, host, node);
    }
    Ok(Value::UNDEFINED)
}

fn element_get_attribute_ns(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns_uri = opt_str(vm, host, args, 0);
    let local = arg_str(vm, host, args, 1);
    let local = attr_local_name_for(vm, node, &local);
    let ns_id = ns_id_from_uri(ns_uri.as_deref());
    let found = with_state(|s| s.page.doc.attr_ns(node, ns_id, &local).map(str::to_owned));
    match found {
        Some(text) => Ok(str_value(vm, &text)),
        None => Ok(Value::NULL),
    }
}

fn element_remove_attribute_ns(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns_uri = opt_str(vm, host, args, 0);
    let local = arg_str(vm, host, args, 1);
    let local = attr_local_name_for(vm, node, &local);
    let ns_id = ns_id_from_uri(ns_uri.as_deref());
    let attr_name = local.to_string();
    let (removed, old) = with_state_mut(|s| {
        let old = s.page.doc.attr_ns(node, ns_id, &local).map(str::to_owned);
        let removed = s.page.doc.remove_attr(node, &local, ns_id);
        if removed {
            s.page.mark_mutated();
        }
        (removed, old)
    });
    if removed {
        bump_dom_epoch();
        ext_notify_attribute(node, &attr_name, old);
        if attr_name.eq_ignore_ascii_case("id") || attr_name.eq_ignore_ascii_case("name") {
            sync_named_after_attr(vm, host, node);
        }
    }
    Ok(Value::UNDEFINED)
}

fn element_has_attribute_ns(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns_uri = opt_str(vm, host, args, 0);
    let local = arg_str(vm, host, args, 1);
    let local = attr_local_name_for(vm, node, &local);
    let ns_id = ns_id_from_uri(ns_uri.as_deref());
    let has = with_state(|s| s.page.doc.attr_ns(node, ns_id, &local).is_some());
    Ok(if has { Value::TRUE } else { Value::FALSE })
}

fn selector_error(msg: String) -> JsError {
    JsError::new(ErrorKind::SyntaxError, msg)
}

fn element_matches(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let matched = with_state_mut(|s| s.page.matches(node, &selector)).map_err(selector_error)?;
    Ok(if matched { Value::TRUE } else { Value::FALSE })
}

fn element_closest(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found = with_state_mut(|s| s.page.closest(node, &selector)).map_err(selector_error)?;
    Ok(wrap_opt(vm, found))
}

fn element_query_selector(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found = with_state_mut(|s| s.page.query_selector(node, &selector)).map_err(selector_error)?;
    Ok(wrap_opt(vm, found))
}

fn element_query_selector_all(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found = with_state_mut(|s| s.page.query_selector_all(node, &selector)).map_err(selector_error)?;
    Ok(node_list_value(vm, host, found, false))
}

fn element_get_elements_by_tag_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let tag = arg_str(vm, host, args, 0);
    let found = with_state(|s| s.page.get_elements_by_tag_name(node, &tag));
    Ok(node_list_value(vm, host, found, true))
}

fn element_get_elements_by_class_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let names = arg_str(vm, host, args, 0);
    let found = with_state(|s| s.page.get_elements_by_class_name(node, &names));
    Ok(node_list_value(vm, host, found, true))
}

fn element_append(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    for child in nodes {
        dom_insert_before(vm, host, node, child, None)?;
    }
    Ok(Value::UNDEFINED)
}

fn element_prepend(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    let reference = first_child_of(vm, node);
    for child in nodes {
        dom_insert_before(vm, host, node, child, reference)?;
    }
    Ok(Value::UNDEFINED)
}

fn element_before(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::Before)?;
    Ok(Value::UNDEFINED)
}

fn element_after(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::After)?;
    Ok(Value::UNDEFINED)
}

fn element_replace_with(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::ReplaceWith)?;
    Ok(Value::UNDEFINED)
}

fn element_replace_children(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    remove_all_children(vm, host, node);
    let nodes = args_to_nodes(vm, host, args)?;
    for child in nodes {
        dom_insert_before(vm, host, node, child, None)?;
    }
    Ok(Value::UNDEFINED)
}

fn element_remove(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(parent) = parent_of(vm, node) {
        dom_remove_child(vm, host, parent, node)?;
    }
    Ok(Value::UNDEFINED)
}

fn insert_adjacent_nodes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    position: &str,
    nodes: Vec<NodeId>,
) -> Result<(), JsError> {
    match position {
        "beforebegin" => {
            if let Some(parent) = parent_of(vm, node) {
                for n in nodes {
                    dom_insert_before(vm, host, parent, n, Some(node))?;
                }
            }
        }
        "afterbegin" => {
            let reference = first_child_of(vm, node);
            for n in nodes {
                dom_insert_before(vm, host, node, n, reference)?;
            }
        }
        "beforeend" => {
            for n in nodes {
                dom_insert_before(vm, host, node, n, None)?;
            }
        }
        "afterend" => {
            if let Some(parent) = parent_of(vm, node) {
                let reference = viable_next_sibling(vm, node, &nodes);
                for n in nodes {
                    dom_insert_before(vm, host, parent, n, reference)?;
                }
            }
        }
        _ => {
            return Err(JsError::new(
                ErrorKind::SyntaxError,
                "insertAdjacent position must be one of 'beforebegin', 'afterbegin', 'beforeend', or 'afterend'",
            ));
        }
    }
    Ok(())
}

fn element_insert_adjacent_html(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let position = arg_str(vm, host, args, 0).to_ascii_lowercase();
    let html = arg_str(vm, host, args, 1);
    let context = if matches!(position.as_str(), "beforebegin" | "afterend") {
        parent_of(vm, node).unwrap_or(node)
    } else {
        node
    };
    let nodes = parse_html_fragment_nodes(vm, context, &html);
    insert_adjacent_nodes(vm, host, node, &position, nodes)?;
    Ok(Value::UNDEFINED)
}

fn element_insert_adjacent_element(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let position = arg_str(vm, host, args, 0).to_ascii_lowercase();
    let element_val = arg(args, 1);
    let Some(element) = WaveWindState::unwrap_node(vm, element_val) else {
        return Ok(Value::NULL);
    };
    insert_adjacent_nodes(vm, host, node, &position, vec![element])?;
    Ok(element_val)
}

fn element_insert_adjacent_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let position = arg_str(vm, host, args, 0).to_ascii_lowercase();
    let text = arg_str(vm, host, args, 1);
    let text_node = with_state_mut(|s| s.page.create_text_node(&text));
    insert_adjacent_nodes(vm, host, node, &position, vec![text_node])?;
    Ok(Value::UNDEFINED)
}

fn element_get_bounding_client_rect(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (x, y, w, h) = element_bounding_rect(vm, node);
    Ok(make_dom_rect(vm, host, f64::from(x), f64::from(y), f64::from(w), f64::from(h)))
}

fn element_get_client_rects(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let rects = with_state_mut(|s| s.page.client_rects(node));
    let mut items = Vec::with_capacity(rects.len());
    for rect in rects {
        items.push(make_dom_rect(
            vm,
            host,
            f64::from(rect.x),
            f64::from(rect.y),
            f64::from(rect.width),
            f64::from(rect.height),
        ));
    }
    Ok(make_js_array(vm, host, &items, None))
}

fn apply_element_scroll(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
    left: Option<f64>,
    top: Option<f64>,
) {
    let is_document = matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node);
    if is_document {
        let (cur_x, cur_y) = with_state(|s| (s.scroll_x, s.scroll_y));
        let x = left.unwrap_or(cur_x).max(0.0);
        let y = top.unwrap_or(cur_y).max(0.0);
        with_state_mut(|s| {
            s.scroll_x = x;
            s.scroll_y = y;
            s.page.layout.set_page_scroll(x as f32, y as f32);
            s.page.mark_mutated();
        });
    } else {
        if let Some(x) = left {
            set_internal(vm, host, this, "__ks_scroll_left", Value::from_number(x.max(0.0)));
        }
        if let Some(y) = top {
            set_internal(vm, host, this, "__ks_scroll_top", Value::from_number(y.max(0.0)));
        }
    }
}

fn scroll_coords_from_args(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> (Option<f64>, Option<f64>) {
    let first = arg(args, 0);
    if first.is_object() {
        let left = get_prop(vm, host, first, "left")
            .ok()
            .filter(|v| !v.is_undefined())
            .map(|v| f64_of(vm, host, v));
        let top = get_prop(vm, host, first, "top")
            .ok()
            .filter(|v| !v.is_undefined())
            .map(|v| f64_of(vm, host, v));
        (left, top)
    } else if args.len() >= 2 || first.is_number() {
        let x = f64_of(vm, host, first);
        let y = if args.len() >= 2 {
            f64_of(vm, host, arg(args, 1))
        } else {
            0.0
        };
        (Some(x), Some(y))
    } else {
        (None, None)
    }
}

fn element_scroll(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (x, y) = scroll_coords_from_args(vm, host, args);
    apply_element_scroll(vm, host, this, node, x, y);
    Ok(Value::UNDEFINED)
}

fn element_scroll_to(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    element_scroll(vm, host, this, args)
}

fn element_scroll_by(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (dx, dy) = scroll_coords_from_args(vm, host, args);
    let is_document = matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node);
    let (cur_x, cur_y) = if is_document {
        with_state(|s| (s.scroll_x, s.scroll_y))
    } else {
        let x = get_internal(vm, host, this, "__ks_scroll_left")
            .map(|v| f64_of(vm, host, v))
            .unwrap_or(0.0);
        let y = get_internal(vm, host, this, "__ks_scroll_top")
            .map(|v| f64_of(vm, host, v))
            .unwrap_or(0.0);
        (x, y)
    };
    let left = dx.map(|d| (cur_x + d).max(0.0));
    let top = dy.map(|d| (cur_y + d).max(0.0));
    apply_element_scroll(vm, host, this, node, left, top);
    Ok(Value::UNDEFINED)
}

fn element_scroll_into_view(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (_x, y, _w, h) = element_bounding_rect(vm, node);
    let (scroll_y, viewport_h) = with_state(|s| (s.scroll_y, f64::from(s.page.doc.viewport().height)));
    let mut target = scroll_y;
    if f64::from(y) < scroll_y {
        target = f64::from(y).max(0.0);
    } else if f64::from(y + h) > scroll_y + viewport_h {
        target = (f64::from(y + h) - viewport_h).max(0.0);
    }
    if (target - scroll_y).abs() > 0.01 {
        let scroll_x = with_state(|s| s.scroll_x);
        with_state_mut(|s| {
            s.scroll_y = target;
            s.page.layout.set_page_scroll(scroll_x as f32, target as f32);
            s.page.mark_mutated();
        });
    }
    Ok(Value::UNDEFINED)
}

fn element_set_pointer_capture(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = arg_i32(vm, host, args, 0);
    set_internal(vm, host, this, "__ks_pointer_capture", Value::from_i32(id));
    Ok(Value::UNDEFINED)
}

fn element_release_pointer_capture(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = arg_i32(vm, host, args, 0);
    let current = get_internal(vm, host, this, "__ks_pointer_capture")
        .and_then(|v| v.as_i32())
        .unwrap_or(id);
    if current == id {
        let key = vm.intern("__ks_pointer_capture");
        let _ = wind::vm::delete_property(vm, host, this, key)?;
    }
    Ok(Value::UNDEFINED)
}

fn element_has_pointer_capture(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = arg_i32(vm, host, args, 0);
    let current = get_internal(vm, host, this, "__ks_pointer_capture").and_then(|v| v.as_i32());
    Ok(if current == Some(id) { Value::TRUE } else { Value::FALSE })
}

fn resolved_promise(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Value {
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

fn element_request_fullscreen(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let doc_root = with_state(|s| s.page.document_root());
    if let Some(doc_val) = with_state(|s| s.reflectors.get(doc_root)).map(Value::from_object) {
        set_internal(vm, host, doc_val, "__ks_fullscreen_element", this);
    } else {
        let doc_val = wrap_node(vm, doc_root);
        set_internal(vm, host, doc_val, "__ks_fullscreen_element", this);
    }
    let _ = node;
    Ok(resolved_promise(vm, host, Value::UNDEFINED))
}

fn element_check_visibility(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if attr_bool(vm, node, "hidden") {
        return Ok(Value::FALSE);
    }
    if let Some(style) = attr_string(vm, node, "style") {
        let compact: String = style
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        if compact.contains("display:none") || compact.contains("visibility:hidden") {
            return Ok(Value::FALSE);
        }
    }
    let _ = host;
    let (_, _, w, h) = element_bounding_rect(vm, node);
    Ok(if w > 0.0 || h > 0.0 { Value::TRUE } else { Value::FALSE })
}

fn noop_method(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn element_animate(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let finished = resolved_promise(vm, host, Value::UNDEFINED);
    let ready = resolved_promise(vm, host, Value::UNDEFINED);
    let play_state = str_value(vm, "running");
    let obj = make_plain_object(
        vm,
        host,
        &[
            ("playState", play_state),
            ("currentTime", Value::from_i32(0)),
            ("finished", finished),
            ("ready", ready),
        ],
    );
    if let Some(id) = obj.as_object() {
        for method in [
            "cancel",
            "play",
            "pause",
            "finish",
            "commitStyles",
            "persist",
            "addEventListener",
            "removeEventListener",
            "dispatchEvent",
        ] {
            install_method(vm, host, id, method, noop_method);
        }
    }
    Ok(obj)
}

fn element_get_animations(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(make_js_array(vm, host, &[], None))
}

fn element_attach_shadow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let init = arg(args, 0);
    let mode = if init.is_object() {
        get_prop_str(vm, host, init, "mode")
    } else {
        String::new()
    };
    let shadow_mode = if mode == "closed" {
        wave_dom::ShadowRootMode::Closed
    } else {
        wave_dom::ShadowRootMode::Open
    };
    let shadow = with_state_mut(|s| s.page.doc.attach_shadow(node, shadow_mode));
    match shadow {
        Some(root) => Ok(wrap_node(vm, root)),
        None => Err(JsError::new(ErrorKind::Error, "Shadow root cannot be created on this element")),
    }
}

// ---------------------------------------------------------------------------
// ARIA IDL reflections (table-driven, installed on Element.prototype)
// ---------------------------------------------------------------------------

struct AriaSpec {
    idl: &'static str,
    attr: &'static str,
    /// Empty means a plain nullable DOMString reflection.
    keywords: &'static [&'static str],
    invalid_val: Option<&'static str>,
    default_val: Option<&'static str>,
}

const ARIA_SPECS: &[AriaSpec] = &[
    AriaSpec { idl: "role", attr: "role", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaBrailleLabel", attr: "aria-braillelabel", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaBrailleRoleDescription", attr: "aria-brailleroledescription", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaColCount", attr: "aria-colcount", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaColIndex", attr: "aria-colindex", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaColIndexText", attr: "aria-colindextext", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaColSpan", attr: "aria-colspan", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaDescription", attr: "aria-description", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaKeyShortcuts", attr: "aria-keyshortcuts", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaLabel", attr: "aria-label", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaLevel", attr: "aria-level", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaPlaceholder", attr: "aria-placeholder", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaPosInSet", attr: "aria-posinset", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaRelevant", attr: "aria-relevant", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaRoleDescription", attr: "aria-roledescription", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaRowCount", attr: "aria-rowcount", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaRowIndex", attr: "aria-rowindex", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaRowIndexText", attr: "aria-rowindextext", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaRowSpan", attr: "aria-rowspan", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaSetSize", attr: "aria-setsize", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaValueMax", attr: "aria-valuemax", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaValueMin", attr: "aria-valuemin", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaValueNow", attr: "aria-valuenow", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaValueText", attr: "aria-valuetext", keywords: &[], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaAtomic", attr: "aria-atomic", keywords: &["true", "false"], invalid_val: Some("false"), default_val: None },
    AriaSpec { idl: "ariaAutoComplete", attr: "aria-autocomplete", keywords: &["inline", "list", "both", "none"], invalid_val: Some("none"), default_val: Some("none") },
    AriaSpec { idl: "ariaBusy", attr: "aria-busy", keywords: &["true", "false"], invalid_val: Some("false"), default_val: Some("false") },
    AriaSpec { idl: "ariaChecked", attr: "aria-checked", keywords: &["true", "false", "mixed"], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaCurrent", attr: "aria-current", keywords: &["page", "step", "location", "date", "time", "true", "false"], invalid_val: Some("true"), default_val: Some("false") },
    AriaSpec { idl: "ariaDisabled", attr: "aria-disabled", keywords: &["true", "false"], invalid_val: Some("false"), default_val: Some("false") },
    AriaSpec { idl: "ariaExpanded", attr: "aria-expanded", keywords: &["true", "false"], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaHasPopup", attr: "aria-haspopup", keywords: &["true", "false", "menu", "dialog", "listbox", "tree", "grid"], invalid_val: Some("false"), default_val: None },
    AriaSpec { idl: "ariaHidden", attr: "aria-hidden", keywords: &["true", "false"], invalid_val: Some("false"), default_val: Some("false") },
    AriaSpec { idl: "ariaInvalid", attr: "aria-invalid", keywords: &["true", "false", "spelling", "grammar"], invalid_val: Some("true"), default_val: Some("false") },
    AriaSpec { idl: "ariaLive", attr: "aria-live", keywords: &["polite", "assertive", "off"], invalid_val: Some("off"), default_val: Some("off") },
    AriaSpec { idl: "ariaModal", attr: "aria-modal", keywords: &["true", "false"], invalid_val: Some("false"), default_val: Some("false") },
    AriaSpec { idl: "ariaMultiLine", attr: "aria-multiline", keywords: &["true", "false"], invalid_val: Some("false"), default_val: Some("false") },
    AriaSpec { idl: "ariaMultiSelectable", attr: "aria-multiselectable", keywords: &["true", "false"], invalid_val: Some("false"), default_val: Some("false") },
    AriaSpec { idl: "ariaOrientation", attr: "aria-orientation", keywords: &["horizontal", "vertical"], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaPressed", attr: "aria-pressed", keywords: &["true", "false", "mixed"], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaReadOnly", attr: "aria-readonly", keywords: &["true", "false"], invalid_val: Some("false"), default_val: Some("false") },
    AriaSpec { idl: "ariaRequired", attr: "aria-required", keywords: &["true", "false"], invalid_val: Some("false"), default_val: Some("false") },
    AriaSpec { idl: "ariaSelected", attr: "aria-selected", keywords: &["true", "false"], invalid_val: None, default_val: None },
    AriaSpec { idl: "ariaSort", attr: "aria-sort", keywords: &["ascending", "descending", "other", "none"], invalid_val: Some("none"), default_val: Some("none") },
];

fn aria_removed_key(attr: &str) -> String {
    format!("__ks_aria_removed_{attr}")
}

fn aria_get_magic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let spec = &ARIA_SPECS[magic as usize];
    let node = this_node(vm, this)?;
    let raw = attr_string(vm, node, spec.attr);
    if spec.keywords.is_empty() {
        return Ok(match raw {
            Some(text) => str_value(vm, &text),
            None => Value::NULL,
        });
    }
    if let Some(text) = raw {
        let lower = text.to_ascii_lowercase();
        for &kw in spec.keywords {
            if kw == lower.as_str() {
                return Ok(str_value(vm, kw));
            }
        }
        return Ok(match spec.invalid_val {
            Some(v) => str_value(vm, v),
            None => Value::NULL,
        });
    }
    // A missing attribute returns its missing-value default, except after an IDL null setter
    // removed it: nullable ARIA reflections then read as null.
    let key = aria_removed_key(spec.attr);
    if get_internal(vm, host, this, &key).is_some() {
        return Ok(Value::NULL);
    }
    Ok(match spec.default_val {
        Some(v) => str_value(vm, v),
        None => Value::NULL,
    })
}

fn aria_set_magic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let spec = &ARIA_SPECS[magic as usize];
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    if value.is_nullish() {
        remove_attr_raw(vm, node, spec.attr);
        if !spec.keywords.is_empty() {
            let key = aria_removed_key(spec.attr);
            set_internal(vm, host, this, &key, Value::TRUE);
        }
    } else {
        let text = str_of(vm, host, value);
        set_attr_raw(vm, node, spec.attr, &text);
        if !spec.keywords.is_empty() {
            let key = aria_removed_key(spec.attr);
            set_internal(vm, host, this, &key, Value::UNDEFINED);
        }
    }
    Ok(Value::UNDEFINED)
}

fn install_aria_reflections(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, element: ObjectId) {
    for (idx, spec) in ARIA_SPECS.iter().enumerate() {
        let magic = idx as u16;
        install_magic_accessor(
            vm,
            host,
            element,
            spec.idl,
            Some((aria_get_magic, magic)),
            Some((aria_set_magic, magic)),
        );
    }
}

// ---------------------------------------------------------------------------
// HTMLElement / SVGElement
// ---------------------------------------------------------------------------

fn html_style_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(ext_style_decl(vm, host, node))
}

fn html_style_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    if value.is_nullish() {
        remove_attr_raw(vm, node, "style");
    } else {
        let css = str_of(vm, host, value);
        set_attr_raw(vm, node, "style", &css);
    }
    Ok(Value::UNDEFINED)
}

fn html_dataset_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(ext_dataset(vm, host, node))
}

fn html_rel_list_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(ext_rel_list(vm, host, node))
}

attr_string_getter!(html_title_get, "title");
attr_string_setter!(html_title_set, "title");
attr_string_getter!(html_lang_get, "lang");
attr_string_setter!(html_lang_set, "lang");
fn html_dir_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let canonical = attr_string(vm, node, "dir")
        .map(|raw| raw.to_ascii_lowercase())
        .filter(|lower| matches!(lower.as_str(), "ltr" | "rtl" | "auto"))
        .unwrap_or_default();
    Ok(str_value(vm, &canonical))
}
attr_string_setter!(html_dir_set, "dir");
bool_attr_getter!(html_hidden_get, "hidden");
bool_attr_setter!(html_hidden_set, "hidden");
bool_attr_getter!(html_autofocus_get, "autofocus");
bool_attr_setter!(html_autofocus_set, "autofocus");
bool_attr_getter!(html_inert_get, "inert");
bool_attr_setter!(html_inert_set, "inert");
attr_string_getter!(html_nonce_get, "nonce");
attr_string_setter!(html_nonce_set, "nonce");
attr_string_getter!(html_access_key_get, "accesskey");
attr_string_setter!(html_access_key_set, "accesskey");

fn html_access_key_label_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let raw = attr_string(vm, node, "accesskey").unwrap_or_default();
    let mut tokens = raw.split_ascii_whitespace();
    let label = match (tokens.next(), tokens.next()) {
        (Some(tok), None) if tok.chars().count() == 1 => {
            format!("Alt+{}", tok.to_ascii_uppercase())
        }
        _ => String::new(),
    };
    Ok(str_value(vm, &label))
}

/// HTML "rules for parsing integers": leading ASCII whitespace, optional sign, then digits.
fn parse_html_integer(raw: &str) -> Option<i64> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b'\t' | b'\n' | 0x0C | b'\r' | b' ') {
        i += 1;
    }
    let mut negative = false;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        negative = bytes[i] == b'-';
        i += 1;
    }
    let digits_start = i;
    let mut value: i64 = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add(i64::from(bytes[i] - b'0'));
        i += 1;
    }
    if i == digits_start {
        return None;
    }
    Some(if negative { -value } else { value })
}

fn html_tab_index_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(raw) = attr_string(vm, node, "tabindex")
        && let Some(n) = parse_html_integer(&raw)
        && n >= i64::from(i32::MIN)
        && n <= i64::from(i32::MAX)
    {
        return Ok(Value::from_i32(n as i32));
    }
    let tag = element_tag(vm, node);
    let default = match tag.as_str() {
        "a" | "area" => attr_exists(vm, node, "href"),
        "button" | "input" | "select" | "textarea" | "iframe" | "object" | "summary" => true,
        _ => false,
    };
    Ok(Value::from_i32(if default { 0 } else { -1 }))
}

fn html_tab_index_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_i32(vm, host, args, 0);
    set_attr_raw(vm, node, "tabindex", &n.to_string());
    Ok(Value::UNDEFINED)
}

fn html_content_editable_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = attr_string(vm, node, "contenteditable")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "inherit".to_owned());
    Ok(str_value(vm, &value))
}

fn html_content_editable_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0).to_ascii_lowercase();
    let normalized = if value.is_empty() { "true".to_owned() } else { value };
    set_attr_raw(vm, node, "contenteditable", &normalized);
    Ok(Value::UNDEFINED)
}

fn content_editable_state(vm: &Vm, node: NodeId) -> Option<bool> {
    let raw = attr_string(vm, node, "contenteditable")?;
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" | "true" | "plaintext-only" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn html_is_content_editable(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let mut cur = Some(node);
    while let Some(n) = cur {
        if let Some(state) = content_editable_state(vm, n) {
            return Ok(if state { Value::TRUE } else { Value::FALSE });
        }
        cur = parent_of(vm, n);
    }
    Ok(Value::FALSE)
}

fn html_inner_text_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}

fn html_inner_text_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = str_of(vm, host, arg(args, 0));
    with_state_mut(|s| {
        s.page.set_text_content(node, &text);
    });
    Ok(Value::UNDEFINED)
}

fn html_offset_metrics(vm: &mut Vm, node: NodeId) -> Option<(f32, f32, f32, f32, Option<NodeId>)> {
    with_state_mut(|s| s.page.offset_metrics(node)).map(|m| {
        (
            m.offset_left,
            m.offset_top,
            m.offset_width,
            m.offset_height,
            m.offset_parent,
        )
    })
}

fn html_offset_width(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let w = html_offset_metrics(vm, node).map(|m| m.2).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(w)))
}
fn html_offset_height(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let h = html_offset_metrics(vm, node).map(|m| m.3).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(h)))
}
fn html_offset_top(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let top = html_offset_metrics(vm, node).map(|m| m.1).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(top)))
}
fn html_offset_left(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let left = html_offset_metrics(vm, node).map(|m| m.0).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(left)))
}
fn html_offset_parent(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let parent = html_offset_metrics(vm, node).and_then(|m| m.4);
    Ok(wrap_opt(vm, parent))
}

fn dispatch_simple_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> bool {
    let event = crate::web_apis::create_event_obj(vm, host, "Event", event_type, bubbles, cancelable);
    let target_val = wrap_node(vm, node);
    dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event).unwrap_or(true)
}

fn html_focus(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let already = with_state(|s| s.page.doc.get_focussed_node_id() == Some(node));
    if already {
        return Ok(Value::UNDEFINED);
    }
    let changed = with_state_mut(|s| s.page.doc.set_focus_to(node));
    if changed {
        dispatch_simple_event(vm, host, node, "focus", false, false);
        dispatch_simple_event(vm, host, node, "focusin", true, false);
    }
    Ok(Value::UNDEFINED)
}

fn html_blur(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let focused = with_state(|s| s.page.doc.get_focussed_node_id());
    if focused == Some(node) {
        with_state_mut(|s| s.page.doc.clear_focus());
        dispatch_simple_event(vm, host, node, "blur", false, false);
        dispatch_simple_event(vm, host, node, "focusout", true, false);
    }
    Ok(Value::UNDEFINED)
}

fn input_type_of(vm: &Vm, node: NodeId) -> String {
    attr_string(vm, node, "type")
        .map(|t| t.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "text".to_owned())
}

fn uncheck_other_radios(vm: &mut Vm, node: NodeId) {
    let name = attr_string(vm, node, "name").unwrap_or_default();
    if name.is_empty() {
        return;
    }
    let root = with_state(|s| s.page.get_root_node(node));
    let candidates = with_state(|s| s.page.get_elements_by_tag_name(root, "input"));
    let mut others = Vec::new();
    for candidate in candidates {
        if candidate != node
            && input_type_of(vm, candidate) == "radio"
            && attr_string(vm, candidate, "name").as_deref() == Some(name.as_str())
            && with_state(|s| s.page.input_checked(candidate))
        {
            others.push(candidate);
        }
    }
    if !others.is_empty() {
        with_state_mut(|s| {
            for other in others {
                s.page.set_input_checked(other, false);
            }
        });
    }
}

fn html_click(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let tag = element_tag(vm, node);
    let input_type = if tag == "input" {
        input_type_of(vm, node)
    } else {
        String::new()
    };
    let is_checkbox = input_type == "checkbox";
    let is_radio = input_type == "radio";
    let was_checked = if is_checkbox || is_radio {
        with_state(|s| s.page.input_checked(node))
    } else {
        false
    };
    if is_checkbox {
        with_state_mut(|s| s.page.set_input_checked(node, !was_checked));
    } else if is_radio {
        with_state_mut(|s| s.page.set_input_checked(node, true));
        uncheck_other_radios(vm, node);
    }
    let event = crate::web_apis::create_event_obj(vm, host, "MouseEvent", "click", true, true);
    let _ = set_prop(vm, host, event, "detail", Value::from_i32(1));
    let target_val = wrap_node(vm, node);
    let not_canceled =
        dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event).unwrap_or(true);
    if !not_canceled && (is_checkbox || is_radio) {
        with_state_mut(|s| s.page.set_input_checked(node, was_checked));
    }
    if not_canceled && (is_checkbox || is_radio) {
        dispatch_simple_event(vm, host, node, "input", true, false);
        dispatch_simple_event(vm, host, node, "change", true, false);
    }
    Ok(Value::UNDEFINED)
}

// Inline `on*` event handler properties. Each pair is a pair of bare fn pointers so Wind's
// prototype NativeFn getter/setter IC hits directly.
macro_rules! on_handler_pair {
    ($get:ident, $set:ident, $event:literal) => {
        fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let Some(key) = target_key_for(vm, this) else {
                return Ok(Value::NULL);
            };
            let atom = vm.intern($event);
            Ok(with_state(|s| s.events.get_inline_handler(key, atom)))
        }
        fn $set(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            if let Some(key) = target_key_for(vm, this) {
                let atom = vm.intern($event);
                let handler = args.first().copied().unwrap_or(Value::NULL);
                with_state_mut(|s| s.events.set_inline_handler(key, atom, handler));
            }
            Ok(Value::UNDEFINED)
        }
    };
}

on_handler_pair!(onclick_get, onclick_set, "click");
on_handler_pair!(ondblclick_get, ondblclick_set, "dblclick");
on_handler_pair!(onmousedown_get, onmousedown_set, "mousedown");
on_handler_pair!(onmouseup_get, onmouseup_set, "mouseup");
on_handler_pair!(onmousemove_get, onmousemove_set, "mousemove");
on_handler_pair!(onmouseover_get, onmouseover_set, "mouseover");
on_handler_pair!(onmouseout_get, onmouseout_set, "mouseout");
on_handler_pair!(onmouseenter_get, onmouseenter_set, "mouseenter");
on_handler_pair!(onmouseleave_get, onmouseleave_set, "mouseleave");
on_handler_pair!(onkeydown_get, onkeydown_set, "keydown");
on_handler_pair!(onkeyup_get, onkeyup_set, "keyup");
on_handler_pair!(onkeypress_get, onkeypress_set, "keypress");
on_handler_pair!(oninput_get, oninput_set, "input");
on_handler_pair!(onchange_get, onchange_set, "change");
on_handler_pair!(onfocus_get, onfocus_set, "focus");
on_handler_pair!(onblur_get, onblur_set, "blur");
on_handler_pair!(onsubmit_get, onsubmit_set, "submit");
on_handler_pair!(onreset_get, onreset_set, "reset");
on_handler_pair!(onscroll_get, onscroll_set, "scroll");
on_handler_pair!(onwheel_get, onwheel_set, "wheel");
on_handler_pair!(ontouchstart_get, ontouchstart_set, "touchstart");
on_handler_pair!(ontouchend_get, ontouchend_set, "touchend");
on_handler_pair!(ontouchmove_get, ontouchmove_set, "touchmove");
on_handler_pair!(onpointerdown_get, onpointerdown_set, "pointerdown");
on_handler_pair!(onpointerup_get, onpointerup_set, "pointerup");
on_handler_pair!(onpointermove_get, onpointermove_set, "pointermove");
on_handler_pair!(onload_get, onload_set, "load");
on_handler_pair!(onerror_get, onerror_set, "error");
on_handler_pair!(oncontextmenu_get, oncontextmenu_set, "contextmenu");
on_handler_pair!(onselect_get, onselect_set, "select");
on_handler_pair!(oninvalid_get, oninvalid_set, "invalid");
on_handler_pair!(oncancel_get, oncancel_set, "cancel");
on_handler_pair!(onclose_get, onclose_set, "close");
on_handler_pair!(onanimationend_get, onanimationend_set, "animationend");
on_handler_pair!(ontransitionend_get, ontransitionend_set, "transitionend");
on_handler_pair!(oncopy_get, oncopy_set, "copy");
on_handler_pair!(oncut_get, oncut_set, "cut");
on_handler_pair!(onpaste_get, onpaste_set, "paste");
on_handler_pair!(onbeforematch_get, onbeforematch_set, "beforematch");

fn install_event_handler_props(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: ObjectId,
) {
    macro_rules! install_on {
        ($name:literal, $get:ident, $set:ident) => {
            install_accessor(vm, host, proto, $name, Some($get), Some($set));
        };
    }
    install_on!("onclick", onclick_get, onclick_set);
    install_on!("ondblclick", ondblclick_get, ondblclick_set);
    install_on!("onmousedown", onmousedown_get, onmousedown_set);
    install_on!("onmouseup", onmouseup_get, onmouseup_set);
    install_on!("onmousemove", onmousemove_get, onmousemove_set);
    install_on!("onmouseover", onmouseover_get, onmouseover_set);
    install_on!("onmouseout", onmouseout_get, onmouseout_set);
    install_on!("onmouseenter", onmouseenter_get, onmouseenter_set);
    install_on!("onmouseleave", onmouseleave_get, onmouseleave_set);
    install_on!("onkeydown", onkeydown_get, onkeydown_set);
    install_on!("onkeyup", onkeyup_get, onkeyup_set);
    install_on!("onkeypress", onkeypress_get, onkeypress_set);
    install_on!("oninput", oninput_get, oninput_set);
    install_on!("onchange", onchange_get, onchange_set);
    install_on!("onfocus", onfocus_get, onfocus_set);
    install_on!("onblur", onblur_get, onblur_set);
    install_on!("onsubmit", onsubmit_get, onsubmit_set);
    install_on!("onreset", onreset_get, onreset_set);
    install_on!("onscroll", onscroll_get, onscroll_set);
    install_on!("onwheel", onwheel_get, onwheel_set);
    install_on!("ontouchstart", ontouchstart_get, ontouchstart_set);
    install_on!("ontouchend", ontouchend_get, ontouchend_set);
    install_on!("ontouchmove", ontouchmove_get, ontouchmove_set);
    install_on!("onpointerdown", onpointerdown_get, onpointerdown_set);
    install_on!("onpointerup", onpointerup_get, onpointerup_set);
    install_on!("onpointermove", onpointermove_get, onpointermove_set);
    install_on!("onload", onload_get, onload_set);
    install_on!("onerror", onerror_get, onerror_set);
    install_on!("oncontextmenu", oncontextmenu_get, oncontextmenu_set);
    install_on!("onselect", onselect_get, onselect_set);
    install_on!("oninvalid", oninvalid_get, oninvalid_set);
    install_on!("oncancel", oncancel_get, oncancel_set);
    install_on!("onclose", onclose_get, onclose_set);
    install_on!("onanimationend", onanimationend_get, onanimationend_set);
    install_on!("ontransitionend", ontransitionend_get, ontransitionend_set);
    install_on!("oncopy", oncopy_get, oncopy_set);
    install_on!("oncut", oncut_get, oncut_set);
    install_on!("onpaste", onpaste_get, onpaste_set);
    install_on!("onbeforematch", onbeforematch_get, onbeforematch_set);
}

// ---------------------------------------------------------------------------
// Form-control shared helpers
// ---------------------------------------------------------------------------

fn nearest_form(vm: &mut Vm, node: NodeId) -> Option<NodeId> {
    if let Some(id) = attr_string(vm, node, "form") {
        let root = with_state(|s| s.page.document_root());
        if let Some(form) = with_state(|s| s.page.doc.get_element_by_id(&id))
            && element_tag(vm, form) == "form"
        {
            let _ = root;
            return Some(form);
        }
    }
    let mut cur = parent_of(vm, node);
    while let Some(n) = cur {
        if element_tag(vm, n) == "form" {
            return Some(n);
        }
        cur = parent_of(vm, n);
    }
    None
}

fn labels_for(vm: &mut Vm, node: NodeId) -> Vec<NodeId> {
    let id = attr_string(vm, node, "id").unwrap_or_default();
    let root = with_state(|s| s.page.document_root());
    let labels = with_state(|s| s.page.get_elements_by_tag_name(root, "label"));
    let mut out = Vec::new();
    for label in labels {
        let is_for = !id.is_empty()
            && attr_string(vm, label, "for").as_deref() == Some(id.as_str());
        let contains = with_state(|s| s.page.contains(label, node));
        if is_for || contains {
            out.push(label);
        }
    }
    out
}

fn input_selection(vm: &Vm, node: NodeId) -> Option<(usize, usize)> {
    with_state(|s| match s.page.doc.form_control_state(node) {
        Some(
            FormControlState::TextInput { selection, .. }
            | FormControlState::TextArea { selection, .. },
        ) => Some(*selection),
        _ => None,
    })
}

fn input_set_selection(vm: &mut Vm, node: NodeId, start: i32, end: i32) {
    let start = start.max(0) as usize;
    let end = end.max(0) as usize;
    with_state_mut(|s| {
        s.page
            .doc
            .set_text_input_selection(node, start, end);
    });
}

fn control_custom_validity(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> String {
    let value = wrap_node(vm, node);
    match get_internal(vm, host, value, "__ks_custom_validity") {
        Some(v) if !v.is_undefined() => str_of(vm, host, v),
        _ => String::new(),
    }
}

fn set_control_custom_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    message: &str,
) {
    let value = wrap_node(vm, node);
    let msg_val = str_value(vm, message);
    set_internal(
        vm,
        host,
        value,
        "__ks_custom_validity",
        msg_val,
    );
}

fn number_to_string_value(n: f64) -> String {
    if !n.is_finite() {
        return String::new();
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

fn control_value(_vm: &Vm, node: NodeId) -> String {
    with_state(|s| match s.page.doc.form_control_state(node) {
        Some(FormControlState::Range { value, .. }) => number_to_string_value(*value),
        _ => s.page.input_value(node),
    })
}

fn control_is_required(vm: &Vm, node: NodeId) -> bool {
    attr_exists(vm, node, "required")
}

fn control_check_validity(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> bool {
    if !control_custom_validity(vm, host, node).is_empty() {
        return false;
    }
    if !control_is_required(vm, node) {
        return true;
    }
    let tag = element_tag(vm, node);
    match tag.as_str() {
        "input" => {
            let ty = input_type_of(vm, node);
            if ty == "checkbox" || ty == "radio" {
                with_state(|s| s.page.input_checked(node))
            } else {
                !control_value(vm, node).is_empty()
            }
        }
        "textarea" | "select" => !control_value(vm, node).is_empty(),
        _ => true,
    }
}

fn form_controls(vm: &mut Vm, form: NodeId) -> Vec<NodeId> {
    let all = with_state(|s| s.page.get_elements_by_tag_name(form, "*"));
    let mut out = Vec::new();
    for node in all {
        let tag = element_tag(vm, node);
        if matches!(
            tag.as_str(),
            "input" | "select" | "textarea" | "button" | "fieldset" | "output" | "object"
        ) {
            out.push(node);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// HTMLInputElement / HTMLTextAreaElement / HTMLSelectElement / HTMLOptionElement
// ---------------------------------------------------------------------------

fn input_value_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = control_value(vm, node);
    Ok(str_value(vm, &value))
}

fn input_value_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    if input_type_of(vm, node) == "range" {
        if let Ok(n) = value.trim().parse::<f64>() {
            with_state_mut(|s| {
                s.page.doc.set_range_input_value(node, n);
            });
        }
    } else {
        with_state_mut(|s| s.page.set_input_value(node, &value));
    }
    Ok(Value::UNDEFINED)
}

fn input_default_value_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(attr_reflect_get(vm, node, "value"))
}
fn input_default_value_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    set_attr_raw(vm, node, "value", &value);
    Ok(Value::UNDEFINED)
}

fn input_checked_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let checked = with_state(|s| s.page.input_checked(node));
    Ok(if checked { Value::TRUE } else { Value::FALSE })
}

fn input_checked_set(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let checked = arg_bool(vm, args, 0);
    with_state_mut(|s| s.page.set_input_checked(node, checked));
    if checked && input_type_of(vm, node) == "radio" {
        uncheck_other_radios(vm, node);
    }
    Ok(Value::UNDEFINED)
}

bool_attr_getter!(input_default_checked_get, "checked");
bool_attr_setter!(input_default_checked_set, "checked");
bool_attr_getter!(input_disabled_get, "disabled");
bool_attr_setter!(input_disabled_set, "disabled");
bool_attr_getter!(input_required_get, "required");
bool_attr_setter!(input_required_set, "required");
bool_attr_getter!(input_read_only_get, "readonly");
bool_attr_setter!(input_read_only_set, "readonly");
bool_attr_getter!(input_multiple_get, "multiple");
bool_attr_setter!(input_multiple_set, "multiple");
attr_string_getter!(input_name_get, "name");
attr_string_setter!(input_name_set, "name");
attr_string_getter!(input_placeholder_get, "placeholder");
attr_string_setter!(input_placeholder_set, "placeholder");
attr_string_getter!(input_autocomplete_get, "autocomplete");
attr_string_setter!(input_autocomplete_set, "autocomplete");
attr_string_getter!(input_min_get, "min");
attr_string_setter!(input_min_set, "min");
attr_string_getter!(input_max_get, "max");
attr_string_setter!(input_max_set, "max");
attr_string_getter!(input_step_get, "step");
attr_string_setter!(input_step_set, "step");
attr_string_getter!(input_pattern_get, "pattern");
attr_string_setter!(input_pattern_set, "pattern");
attr_string_getter!(input_accept_get, "accept");
attr_string_setter!(input_accept_set, "accept");

fn input_type_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = input_type_of(vm, node);
    Ok(str_value(vm, &ty))
}
fn input_type_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = arg_str(vm, host, args, 0).to_ascii_lowercase();
    set_attr_raw(vm, node, "type", &ty);
    Ok(Value::UNDEFINED)
}

fn selection_start_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    match input_selection(vm, node) {
        Some((a, b)) => Ok(Value::from_u32(a.min(b) as u32)),
        None => Ok(Value::NULL),
    }
}
fn selection_end_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    match input_selection(vm, node) {
        Some((a, b)) => Ok(Value::from_u32(a.max(b) as u32)),
        None => Ok(Value::NULL),
    }
}
fn selection_start_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let start = arg_i32(vm, host, args, 0);
    let end = input_selection(vm, node).map(|(_, b)| b as i32).unwrap_or(start);
    input_set_selection(vm, node, start, end);
    Ok(Value::UNDEFINED)
}
fn selection_end_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let end = arg_i32(vm, host, args, 0);
    let start = input_selection(vm, node).map(|(a, _)| a as i32).unwrap_or(0);
    input_set_selection(vm, node, start, end);
    Ok(Value::UNDEFINED)
}

fn input_form_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = nearest_form(vm, node);
    Ok(wrap_opt(vm, form))
}

fn input_labels_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let labels = labels_for(vm, node);
    Ok(node_list_value(vm, host, labels, false))
}

fn input_set_selection_range(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let start = arg_i32(vm, host, args, 0);
    let end = if args.get(1).is_some_and(|v| !v.is_undefined()) {
        arg_i32(vm, host, args, 1)
    } else {
        start
    };
    input_set_selection(vm, node, start, end);
    Ok(Value::UNDEFINED)
}

fn input_select(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let len = control_value(vm, node).len() as i32;
    input_set_selection(vm, node, 0, len);
    Ok(Value::UNDEFINED)
}

fn input_check_validity(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(if control_check_validity(vm, host, node) { Value::TRUE } else { Value::FALSE })
}

fn input_set_custom_validity(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let message = arg_str(vm, host, args, 0);
    set_control_custom_validity(vm, host, node, &message);
    Ok(Value::UNDEFINED)
}

// TextArea
fn textarea_value_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = control_value(vm, node);
    Ok(str_value(vm, &value))
}
fn textarea_value_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    with_state_mut(|s| s.page.set_input_value(node, &value));
    Ok(Value::UNDEFINED)
}
fn textarea_default_value_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}
fn textarea_default_value_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = str_of(vm, host, arg(args, 0));
    with_state_mut(|s| s.page.set_text_content(node, &text));
    Ok(Value::UNDEFINED)
}

bool_attr_getter!(textarea_disabled_get, "disabled");
bool_attr_setter!(textarea_disabled_set, "disabled");
bool_attr_getter!(textarea_required_get, "required");
bool_attr_setter!(textarea_required_set, "required");
bool_attr_getter!(textarea_read_only_get, "readonly");
bool_attr_setter!(textarea_read_only_set, "readonly");
attr_string_getter!(textarea_name_get, "name");
attr_string_setter!(textarea_name_set, "name");
attr_string_getter!(textarea_placeholder_get, "placeholder");
attr_string_setter!(textarea_placeholder_set, "placeholder");

fn textarea_rows_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let rows = attr_string(vm, node, "rows")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(2);
    Ok(Value::from_i32(rows))
}
fn textarea_rows_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_u32(vm, host, args, 0);
    set_attr_raw(vm, node, "rows", &n.to_string());
    Ok(Value::UNDEFINED)
}
fn textarea_cols_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let cols = attr_string(vm, node, "cols")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(20);
    Ok(Value::from_i32(cols))
}
fn textarea_cols_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_u32(vm, host, args, 0);
    set_attr_raw(vm, node, "cols", &n.to_string());
    Ok(Value::UNDEFINED)
}

// Select / Option helpers
fn select_options(vm: &mut Vm, select: NodeId) -> Vec<NodeId> {
    with_state(|s| s.page.get_elements_by_tag_name(select, "option"))
}

fn option_value_string(vm: &Vm, option: NodeId) -> String {
    if let Some(value) = attr_string(vm, option, "value") {
        return value;
    }
    with_state(|s| s.page.text_content(option))
}

fn select_selected_index_for(vm: &mut Vm, select: NodeId, options: &[NodeId]) -> i32 {
    for (i, &opt) in options.iter().enumerate() {
        if attr_exists(vm, opt, "selected") {
            return i as i32;
        }
    }
    let state_index = with_state(|s| match s.page.doc.form_control_state(select) {
        Some(FormControlState::Select { selected_index, .. }) => *selected_index,
        _ => None,
    });
    if let Some(idx) = state_index
        && (idx as usize) < options.len()
    {
        return idx as i32;
    }
    let multiple = attr_exists(vm, select, "multiple");
    if !multiple && !options.is_empty() {
        0
    } else {
        -1
    }
}

fn select_apply_selected_index(vm: &mut Vm, select: NodeId, options: &[NodeId], index: i32) {
    let target = if index >= 0 && (index as usize) < options.len() {
        Some(index as usize)
    } else {
        None
    };
    let mut label = String::new();
    if let Some(i) = target {
        label = with_state(|s| s.page.text_content(options[i]));
    }
    for (i, &opt) in options.iter().enumerate() {
        let should = target == Some(i);
        let local = LocalName::from("selected");
        with_state_mut(|s| {
            if should {
                s.page.set_attribute(opt, local, "");
            } else {
                s.page.remove_attribute(opt, &LocalName::from("selected"));
            }
        });
    }
    let updated = with_state_mut(|s| {
        if let Some(FormControlState::Select {
            selected_index,
            label: live_label,
        }) = s.page.doc.form_control_state_mut(select)
        {
            *selected_index = target;
            *live_label = label.clone();
            true
        } else {
            false
        }
    });
    if !updated {
        with_state_mut(|s| {
            s.page.doc.set_select_label(select, Some(&label));
        });
    }
}

fn select_value_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = select_options(vm, node);
    let index = select_selected_index_for(vm, node, &options);
    if index < 0 || (index as usize) >= options.len() {
        return Ok(str_value(vm, ""));
    }
    let value = option_value_string(vm, options[index as usize]);
    Ok(str_value(vm, &value))
}

fn select_value_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let wanted = arg_str(vm, host, args, 0);
    let options = select_options(vm, node);
    let mut found = -1;
    for (i, &opt) in options.iter().enumerate() {
        if option_value_string(vm, opt) == wanted {
            found = i as i32;
            break;
        }
    }
    if attr_exists(vm, node, "multiple") {
        for (i, &opt) in options.iter().enumerate() {
            let local = LocalName::from("selected");
            let should = i as i32 == found;
            with_state_mut(|s| {
                if should {
                    s.page.set_attribute(opt, local, "");
                } else {
                    s.page.remove_attribute(opt, &LocalName::from("selected"));
                }
            });
        }
        let label = if found >= 0 {
            with_state(|s| s.page.text_content(options[found as usize]))
        } else {
            String::new()
        };
        with_state_mut(|s| {
            if let Some(FormControlState::Select {
                selected_index,
                label: live_label,
            }) = s.page.doc.form_control_state_mut(node)
            {
                *selected_index = (found >= 0).then_some(found as usize);
                *live_label = label;
            }
        });
    } else {
        select_apply_selected_index(vm, node, &options, found);
    }
    Ok(Value::UNDEFINED)
}

bool_attr_getter!(select_disabled_get, "disabled");
bool_attr_setter!(select_disabled_set, "disabled");
bool_attr_getter!(select_required_get, "required");
bool_attr_setter!(select_required_set, "required");
bool_attr_getter!(select_multiple_get, "multiple");
bool_attr_setter!(select_multiple_set, "multiple");
attr_string_getter!(select_name_get, "name");
attr_string_setter!(select_name_set, "name");

fn select_options_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = select_options(vm, node);
    Ok(node_list_value(vm, host, options, true))
}

fn select_selected_index_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = select_options(vm, node);
    let index = select_selected_index_for(vm, node, &options);
    Ok(Value::from_i32(index))
}

fn select_selected_index_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let index = arg_i32(vm, host, args, 0);
    let options = select_options(vm, node);
    select_apply_selected_index(vm, node, &options, index);
    Ok(Value::UNDEFINED)
}

fn select_selected_options_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = select_options(vm, node);
    let mut selected = Vec::new();
    if attr_exists(vm, node, "multiple") {
        for &opt in &options {
            if attr_exists(vm, opt, "selected") {
                selected.push(opt);
            }
        }
    } else {
        let idx = select_selected_index_for(vm, node, &options);
        if idx >= 0 && (idx as usize) < options.len() {
            selected.push(options[idx as usize]);
        }
    }
    Ok(node_list_value(vm, host, selected, false))
}

fn select_type_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = if attr_exists(vm, node, "multiple") {
        "select-multiple"
    } else {
        "select-one"
    };
    Ok(str_value(vm, ty))
}

fn select_form_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = nearest_form(vm, node);
    Ok(wrap_opt(vm, form))
}

fn select_check_validity(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(if control_check_validity(vm, host, node) { Value::TRUE } else { Value::FALSE })
}

fn option_value_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = option_value_string(vm, node);
    Ok(str_value(vm, &value))
}
fn option_value_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    set_attr_raw(vm, node, "value", &value);
    Ok(Value::UNDEFINED)
}
fn option_text_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}
fn option_text_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = str_of(vm, host, arg(args, 0));
    with_state_mut(|s| s.page.set_text_content(node, &text));
    Ok(Value::UNDEFINED)
}
bool_attr_getter!(option_disabled_get, "disabled");
bool_attr_setter!(option_disabled_set, "disabled");
bool_attr_getter!(option_default_selected_get, "selected");
bool_attr_setter!(option_default_selected_set, "selected");

fn option_owner_select(vm: &mut Vm, node: NodeId) -> Option<NodeId> {
    let mut cur = parent_of(vm, node);
    while let Some(n) = cur {
        if element_tag(vm, n) == "select" {
            return Some(n);
        }
        cur = parent_of(vm, n);
    }
    None
}

fn option_selected_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(select) = option_owner_select(vm, node) {
        let options = select_options(vm, select);
        if attr_exists(vm, select, "multiple") {
            let selected = attr_exists(vm, node, "selected");
            return Ok(if selected { Value::TRUE } else { Value::FALSE });
        }
        let idx = select_selected_index_for(vm, select, &options);
        let my_idx = options.iter().position(|&o| o == node).map(|i| i as i32);
        let selected = my_idx.is_some_and(|i| i == idx);
        return Ok(if selected { Value::TRUE } else { Value::FALSE });
    }
    Ok(if attr_exists(vm, node, "selected") { Value::TRUE } else { Value::FALSE })
}

fn option_selected_set(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selected = arg_bool(vm, args, 0);
    if let Some(select) = option_owner_select(vm, node) {
        let options = select_options(vm, select);
        if attr_exists(vm, select, "multiple") {
            set_bool_attr(vm, node, "selected", selected);
        } else if selected {
            if let Some(idx) = options.iter().position(|&o| o == node) {
                select_apply_selected_index(vm, select, &options, idx as i32);
            }
        } else {
            remove_attr_raw(vm, node, "selected");
        }
    } else {
        set_bool_attr(vm, node, "selected", selected);
    }
    Ok(Value::UNDEFINED)
}

fn option_index_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(select) = option_owner_select(vm, node) {
        let options = select_options(vm, select);
        if let Some(idx) = options.iter().position(|&o| o == node) {
            return Ok(Value::from_u32(idx as u32));
        }
    }
    Ok(Value::from_i32(0))
}

fn option_form_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = option_owner_select(vm, node).and_then(|s| nearest_form(vm, s));
    Ok(wrap_opt(vm, form))
}

fn svg_create_svg_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(make_dom_rect(vm, host, 0.0, 0.0, 0.0, 0.0))
}

// ---------------------------------------------------------------------------
// HTMLButtonElement / HTMLFormElement
// ---------------------------------------------------------------------------

fn button_type_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = attr_string(vm, node, "type")
        .map(|t| t.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "submit".to_owned());
    Ok(str_value(vm, &ty))
}
fn button_type_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = arg_str(vm, host, args, 0).to_ascii_lowercase();
    set_attr_raw(vm, node, "type", &ty);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(button_value_get, "value");
attr_string_setter!(button_value_set, "value");
attr_string_getter!(button_name_get, "name");
attr_string_setter!(button_name_set, "name");
bool_attr_getter!(button_disabled_get, "disabled");
bool_attr_setter!(button_disabled_set, "disabled");
fn button_form_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = nearest_form(vm, node);
    Ok(wrap_opt(vm, form))
}
fn button_check_validity(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(if control_check_validity(vm, host, node) { Value::TRUE } else { Value::FALSE })
}

fn resolve_url_attr(vm: &Vm, node: NodeId, attr: &str) -> String {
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

fn form_action_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let action = resolve_url_attr(vm, node, "action");
    let action = if action.is_empty() {
        with_state(|s| s.url.to_string())
    } else {
        action
    };
    Ok(str_value(vm, &action))
}
fn form_action_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "action", &value);
    Ok(Value::UNDEFINED)
}
fn form_method_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let method = attr_string(vm, node, "method")
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "get".to_owned());
    Ok(str_value(vm, &method))
}
fn form_method_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0).to_ascii_lowercase();
    set_attr_raw(vm, node, "method", &value);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(form_name_get, "name");
attr_string_setter!(form_name_set, "name");
attr_string_getter!(form_target_get, "target");
attr_string_setter!(form_target_set, "target");

fn form_elements_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let controls = form_controls(vm, node);
    Ok(node_list_value(vm, host, controls, true))
}

fn dispatch_form_event(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, form: NodeId, event_type: &str) -> bool {
    let event = crate::web_apis::create_event_obj(vm, host, "Event", event_type, true, true);
    let target_val = wrap_node(vm, form);
    dispatch_event_on(vm, host, TargetKey::Node(form), target_val, event).unwrap_or(true)
}

fn form_submit(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let _ = dispatch_form_event(vm, host, node, "submit");
    Ok(Value::UNDEFINED)
}

fn form_request_submit(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let submitter = arg(args, 0);
    let event = crate::web_apis::create_event_obj(vm, host, "SubmitEvent", "submit", true, true);
    if submitter.is_object() {
        let _ = set_prop(vm, host, event, "submitter", submitter);
    }
    let target_val = wrap_node(vm, node);
    let _ = dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event);
    Ok(Value::UNDEFINED)
}

fn reset_form_controls(vm: &mut Vm, form: NodeId) {
    let controls = form_controls(vm, form);
    for control in controls {
        let tag = element_tag(vm, control);
        match tag.as_str() {
            "input" => {
                let ty = input_type_of(vm, control);
                if ty == "checkbox" || ty == "radio" {
                    let default_checked = attr_exists(vm, control, "checked");
                    with_state_mut(|s| s.page.set_input_checked(control, default_checked));
                } else {
                    let default_value = attr_string(vm, control, "value").unwrap_or_default();
                    with_state_mut(|s| s.page.set_input_value(control, &default_value));
                }
            }
            "textarea" => {
                let default_value = with_state(|s| s.page.text_content(control));
                with_state_mut(|s| s.page.set_input_value(control, &default_value));
            }
            "select" => {
                let options = select_options(vm, control);
                let multiple = attr_exists(vm, control, "multiple");
                if multiple {
                    for &opt in &options {
                        let selected = attr_exists(vm, opt, "selected");
                        if selected {
                            let local = LocalName::from("selected");
                            with_state_mut(|s| {
                                s.page.set_attribute(opt, local, "");
                            });
                        } else {
                            remove_attr_raw(vm, opt, "selected");
                        }
                    }
                } else {
                    let mut index = -1;
                    for (i, &opt) in options.iter().enumerate() {
                        if attr_exists(vm, opt, "selected") {
                            index = i as i32;
                            break;
                        }
                    }
                    if index < 0 && !options.is_empty() {
                        index = 0;
                    }
                    select_apply_selected_index(vm, control, &options, index);
                }
            }
            _ => {}
        }
    }
}

fn form_reset(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let not_canceled = dispatch_form_event(vm, host, node, "reset");
    if not_canceled {
        reset_form_controls(vm, node);
    }
    Ok(Value::UNDEFINED)
}

fn form_check_validity(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let controls = form_controls(vm, node);
    for control in controls {
        if !control_check_validity(vm, host, control) {
            return Ok(Value::FALSE);
        }
    }
    Ok(Value::TRUE)
}

// ---------------------------------------------------------------------------
// HTMLAnchorElement / HTMLAreaElement / HTMLBaseElement
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct AnchorParts {
    href: String,
    protocol: String,
    username: String,
    password: String,
    host: String,
    hostname: String,
    port: String,
    pathname: String,
    search: String,
    hash: String,
    origin: String,
}

enum AnchorResolved {
    Url(Url),
    Parts(AnchorParts),
}

impl AnchorResolved {
    fn parts(&self) -> AnchorParts {
        match self {
            AnchorResolved::Url(url) => anchor_parts_from_url(url),
            AnchorResolved::Parts(parts) => parts.clone(),
        }
    }

    fn into_url(self) -> Option<Url> {
        match self {
            AnchorResolved::Url(url) => Some(url),
            AnchorResolved::Parts(parts) => Url::parse(&parts.href).ok(),
        }
    }
}

fn anchor_parts_from_url(url: &Url) -> AnchorParts {
    let scheme = url.scheme();
    let origin = if scheme == "blob" {
        match Url::parse(url.path()) {
            Ok(inner) if matches!(inner.scheme(), "http" | "https" | "file") => {
                inner.origin().ascii_serialization()
            }
            _ => "null".to_owned(),
        }
    } else {
        url.origin().ascii_serialization()
    };
    let host = match url.port() {
        Some(port) => format!("{}:{}", url.host_str().unwrap_or(""), port),
        None => url.host_str().unwrap_or("").to_owned(),
    };
    AnchorParts {
        href: url.to_string(),
        protocol: format!("{scheme}:"),
        username: url.username().to_owned(),
        password: url.password().unwrap_or("").to_owned(),
        host,
        hostname: url.host_str().unwrap_or("").to_owned(),
        port: url.port().map(|p| p.to_string()).unwrap_or_default(),
        pathname: url.path().to_owned(),
        search: match url.query() {
            Some(q) if !q.is_empty() => format!("?{q}"),
            _ => String::new(),
        },
        hash: match url.fragment() {
            Some(f) if !f.is_empty() => format!("#{f}"),
            _ => String::new(),
        },
        origin,
    }
}

fn preprocess_url_input(raw: &str) -> String {
    let mut filtered = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\t' | '\n' | '\r') {
            continue;
        }
        filtered.push(ch);
    }
    filtered
        .trim_matches(|c: char| (c as u32) <= 0x20)
        .to_owned()
}

fn scheme_colon_index(chars: &[char]) -> Option<usize> {
    if chars.is_empty() || !chars[0].is_ascii_alphabetic() {
        return None;
    }
    let mut i = 1;
    while i < chars.len()
        && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '+' | '-' | '.'))
    {
        i += 1;
    }
    if i < chars.len() && chars[i] == ':' {
        Some(i)
    } else {
        None
    }
}

fn detect_scheme(input: &str) -> Option<String> {
    let chars: Vec<char> = input.chars().collect();
    let i = scheme_colon_index(&chars)?;
    Some(chars[..i].iter().collect::<String>().to_ascii_lowercase())
}

fn normalize_special_slashes(input: &str, base: &Url) -> String {
    if matches!(base.scheme(), "http" | "https" | "ws" | "wss" | "ftp") {
        let bytes = input.as_bytes();
        let mut n = 0;
        while n < bytes.len() && (bytes[n] == b'/' || bytes[n] == b'\\') {
            n += 1;
        }
        if n >= 2 {
            let mut out = String::with_capacity(input.len() - n + 2);
            out.push_str("//");
            out.push_str(&input[n..]);
            return out;
        }
    }
    input.to_owned()
}

fn normalize_opaque_url(mut url: Url) -> Url {
    let special = matches!(url.scheme(), "http" | "https" | "ws" | "wss" | "ftp" | "file");
    if !special && url.cannot_be_a_base() {
        let text = url.as_str().to_owned();
        if let Some(colon) = text.find(':') {
            let after = colon + 1;
            let rest = &text[after..];
            let end_rel = rest
                .find(|c: char| c == '?' || c == '#')
                .unwrap_or(rest.len());
            if end_rel > 0 && rest.as_bytes()[end_rel - 1] == b' ' {
                let mut fixed = String::with_capacity(text.len() + 2);
                fixed.push_str(&text[..after + end_rel - 1]);
                fixed.push_str("%20");
                fixed.push_str(&text[after + end_rel..]);
                if let Ok(parsed) = Url::parse(&fixed) {
                    url = parsed;
                }
            }
        }
    } else if !url.cannot_be_a_base() {
        let text = url.as_str().to_owned();
        let mut path_end = text.len();
        if let Some(fragment) = url.fragment() {
            path_end -= fragment.len() + 1;
        }
        if let Some(query) = url.query() {
            path_end -= query.len() + 1;
        }
        let path_len = url.path().len();
        if path_end >= path_len {
            let path_start = path_end - path_len;
            if text[path_start..path_end].contains('^') {
                let mut fixed = String::with_capacity(text.len() + 2);
                fixed.push_str(&text[..path_start]);
                fixed.push_str(&text[path_start..path_end].replace('^', "%5E"));
                fixed.push_str(&text[path_end..]);
                if let Ok(parsed) = Url::parse(&fixed) {
                    url = parsed;
                }
            }
        }
    }
    url
}

fn parse_xn_fallback(input: &str) -> Option<AnchorParts> {
    let colon = input.find(':')?;
    let scheme = input[..colon].to_ascii_lowercase();
    if scheme.is_empty()
        || !scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let rest = input[colon + 1..].strip_prefix("//")?;
    let auth_end = rest
        .find(|c: char| matches!(c, '/' | '?' | '#'))
        .unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.contains('@') || authority.contains(':') {
        return None;
    }
    let host = authority.to_ascii_lowercase();
    if !host.contains("xn--") {
        return None;
    }
    if !host
        .split('.')
        .all(|label| {
            !label.is_empty()
                && label
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
    {
        return None;
    }
    let tail = &rest[auth_end..];
    let (before_fragment, fragment) = match tail.find('#') {
        Some(i) => (&tail[..i], Some(&tail[i + 1..])),
        None => (tail, None),
    };
    let (path_part, query) = match before_fragment.find('?') {
        Some(i) => (&before_fragment[..i], Some(&before_fragment[i + 1..])),
        None => (before_fragment, None),
    };
    let special = matches!(scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp" | "file");
    let pathname = if path_part.is_empty() && special {
        "/".to_owned()
    } else {
        path_part.to_owned()
    };
    let mut href = format!("{scheme}://{host}{pathname}");
    if let Some(q) = query {
        href.push('?');
        href.push_str(q);
    }
    if let Some(f) = fragment {
        href.push('#');
        href.push_str(f);
    }
    let origin = if matches!(scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp") {
        format!("{scheme}://{host}")
    } else {
        "null".to_owned()
    };
    Some(AnchorParts {
        href,
        protocol: format!("{scheme}:"),
        username: String::new(),
        password: String::new(),
        host: host.clone(),
        hostname: host,
        port: String::new(),
        pathname,
        search: query.map(|q| format!("?{q}")).unwrap_or_default(),
        hash: fragment.map(|f| format!("#{f}")).unwrap_or_default(),
        origin,
    })
}

struct FileBase {
    host: String,
    path: Vec<String>,
    query: Option<String>,
}

impl FileBase {
    fn from_url(url: &Url) -> Self {
        let host = url.host_str().unwrap_or("").to_owned();
        let path_str = url.path();
        let path = match path_str.strip_prefix('/') {
            Some(stripped) => stripped.split('/').map(|s| s.to_owned()).collect(),
            None => path_str.split('/').map(|s| s.to_owned()).collect(),
        };
        FileBase {
            host,
            path,
            query: url.query().map(|q| q.to_owned()),
        }
    }
}

struct FileUrlState {
    host: String,
    path: Vec<String>,
    query: Option<String>,
    fragment: Option<String>,
}

#[derive(Clone, Copy)]
enum FileState {
    File,
    FileSlash,
    FileHost,
    PathStart,
    Path,
    Query,
    Fragment,
}

enum UrlEncodeSet {
    Path,
    SpecialQuery,
    Fragment,
}

fn percent_encode_url(text: &str, set: UrlEncodeSet) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let cp = ch as u32;
        let encode = cp <= 0x20
            || cp > 0x7e
            || match set {
                UrlEncodeSet::Path => {
                    matches!(ch, '"' | '#' | '<' | '>' | '?' | '^' | '`' | '{' | '}')
                }
                UrlEncodeSet::SpecialQuery => matches!(ch, '"' | '#' | '<' | '>' | '\''),
                UrlEncodeSet::Fragment => matches!(ch, '"' | '<' | '>' | '`'),
            };
        if encode {
            let mut buf = [0u8; 4];
            for &byte in ch.encode_utf8(&mut buf).as_bytes() {
                out.push('%');
                out.push_str(&format!("{byte:02X}"));
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn starts_with_windows_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || !matches!(bytes[1], b':' | b'|') {
        return false;
    }
    bytes.len() == 2 || matches!(bytes[2], b'/' | b'\\' | b'?' | b'#')
}

fn is_windows_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 2
        && bytes[0].is_ascii_alphabetic()
        && matches!(bytes[1], b':' | b'|')
}

fn is_normalized_windows_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_double_dot_segment(seg: &str) -> bool {
    matches!(
        seg,
        ".." | "%2e%2e"
            | "%2e%2E"
            | "%2E%2e"
            | "%2E%2E"
            | "%2e."
            | "%2E."
            | ".%2e"
            | ".%2E"
    )
}

fn is_single_dot_segment(seg: &str) -> bool {
    matches!(seg, "." | "%2e" | "%2E")
}

fn shorten_file_path(url: &mut FileUrlState) {
    if url.path.len() == 1 && is_normalized_windows_drive_letter(&url.path[0]) {
        return;
    }
    url.path.pop();
}

fn percent_decode_host(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn parse_file_host_buffer(buffer: &str) -> Option<String> {
    if buffer.is_empty() {
        return Some(String::new());
    }
    if buffer.starts_with('[') {
        if !buffer.ends_with(']') {
            return None;
        }
        let parsed = Url::parse(&format!("http://{buffer}/")).ok()?;
        return Some(parsed.host_str()?.to_owned());
    }
    let decoded = percent_decode_host(buffer)?;
    let lower = decoded.to_ascii_lowercase();
    for ch in lower.chars() {
        if (ch as u32) <= 0x20 || (ch as u32) > 0x7e {
            return None;
        }
        if matches!(
            ch,
            ':' | '/' | '?' | '#' | '@' | '[' | '\\' | ']' | '^' | '|' | '<' | '>' | '%'
        ) {
            return None;
        }
    }
    if lower == "localhost" {
        return Some(String::new());
    }
    if let Ok(parsed) = Url::parse(&format!("http://{lower}/"))
        && let Some(host) = parsed.host_str()
    {
        return Some(host.to_owned());
    }
    if lower.contains("xn--") {
        let labels_ok = lower.split('.').all(|label| {
            !label.is_empty()
                && label
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
        if labels_ok {
            return Some(lower);
        }
    }
    None
}

fn finish_file_url(url: &FileUrlState) -> AnchorParts {
    let mut pathname = String::new();
    for segment in &url.path {
        pathname.push('/');
        pathname.push_str(segment);
    }
    let mut href = format!("file://{}{}", url.host, pathname);
    let search = match &url.query {
        Some(q) if !q.is_empty() => format!("?{q}"),
        _ => String::new(),
    };
    let hash = match &url.fragment {
        Some(f) if !f.is_empty() => format!("#{f}"),
        _ => String::new(),
    };
    if let Some(q) = &url.query {
        href.push('?');
        href.push_str(q);
    }
    if let Some(f) = &url.fragment {
        href.push('#');
        href.push_str(f);
    }
    AnchorParts {
        href,
        protocol: "file:".to_owned(),
        username: String::new(),
        password: String::new(),
        host: url.host.clone(),
        hostname: url.host.clone(),
        port: String::new(),
        pathname,
        search,
        hash,
        origin: "null".to_owned(),
    }
}

fn parse_file_url_parts(pre: &str, base: &Url) -> Option<AnchorParts> {
    let chars: Vec<char> = pre.chars().collect();
    let base_file = if base.scheme() == "file" {
        Some(FileBase::from_url(base))
    } else {
        None
    };
    let ptr = if let Some(colon) = scheme_colon_index(&chars) {
        let scheme: String = chars[..colon].iter().collect::<String>().to_ascii_lowercase();
        if scheme != "file" {
            return None;
        }
        colon as isize + 1
    } else {
        if base_file.is_none() {
            return None;
        }
        0
    };
    let mut state = FileState::File;
    let mut pointer = ptr;
    let mut buffer = String::new();
    let n = chars.len() as isize;
    let mut url = FileUrlState {
        host: String::new(),
        path: Vec::new(),
        query: None,
        fragment: None,
    };
    loop {
        let ch: Option<char> = if pointer >= 0 && pointer < n {
            Some(chars[pointer as usize])
        } else {
            None
        };
        match state {
            FileState::File => {
                url.host.clear();
                if matches!(ch, Some('/') | Some('\\')) {
                    state = FileState::FileSlash;
                } else if let Some(base_file) = base_file.as_ref() {
                    url.host = base_file.host.clone();
                    url.path = base_file.path.clone();
                    url.query = base_file.query.clone();
                    match ch {
                        Some('?') => {
                            url.query = Some(String::new());
                            state = FileState::Query;
                        }
                        Some('#') => {
                            url.fragment = Some(String::new());
                            state = FileState::Fragment;
                        }
                        Some(_) => {
                            url.query = None;
                            let slice: String = if pointer >= 0 {
                                chars[pointer as usize..].iter().collect()
                            } else {
                                String::new()
                            };
                            if !starts_with_windows_drive_letter(&slice) {
                                shorten_file_path(&mut url);
                            } else {
                                url.path.clear();
                            }
                            state = FileState::Path;
                            pointer -= 1;
                        }
                        None => {}
                    }
                } else {
                    state = FileState::Path;
                    pointer -= 1;
                }
            }
            FileState::FileSlash => {
                if matches!(ch, Some('/') | Some('\\')) {
                    state = FileState::FileHost;
                } else {
                    if let Some(base_file) = base_file.as_ref() {
                        url.host = base_file.host.clone();
                        let slice: String = if pointer >= 0 {
                            chars[pointer as usize..].iter().collect()
                        } else {
                            String::new()
                        };
                        if !starts_with_windows_drive_letter(&slice)
                            && !base_file.path.is_empty()
                            && is_normalized_windows_drive_letter(&base_file.path[0])
                        {
                            url.path.push(base_file.path[0].clone());
                        }
                    }
                    state = FileState::Path;
                    pointer -= 1;
                }
            }
            FileState::FileHost => {
                if ch.is_none() || matches!(ch, Some('/') | Some('\\') | Some('?') | Some('#')) {
                    pointer -= 1;
                    if is_windows_drive_letter(&buffer) {
                        state = FileState::Path;
                    } else if buffer.is_empty() {
                        url.host.clear();
                        state = FileState::PathStart;
                    } else {
                        let host = parse_file_host_buffer(&buffer)?;
                        url.host = host;
                        buffer.clear();
                        state = FileState::PathStart;
                    }
                } else if let Some(c) = ch {
                    buffer.push(c);
                }
            }
            FileState::PathStart => {
                state = FileState::Path;
                if !matches!(ch, Some('/') | Some('\\')) {
                    pointer -= 1;
                }
            }
            FileState::Path => {
                if ch.is_none() || matches!(ch, Some('/') | Some('\\') | Some('?') | Some('#')) {
                    let is_sep = matches!(ch, Some('/') | Some('\\'));
                    let seg = buffer.clone();
                    if is_double_dot_segment(&seg) {
                        shorten_file_path(&mut url);
                        if !is_sep {
                            url.path.push(String::new());
                        }
                    } else if is_single_dot_segment(&seg) {
                        if !is_sep {
                            url.path.push(String::new());
                        }
                    } else {
                        let out = if url.path.is_empty() && is_windows_drive_letter(&seg) {
                            let mut fixed = String::new();
                            fixed.push(seg.chars().next().unwrap_or('a'));
                            fixed.push(':');
                            fixed
                        } else {
                            seg
                        };
                        url.path.push(percent_encode_url(&out, UrlEncodeSet::Path));
                    }
                    buffer.clear();
                    match ch {
                        Some('?') => {
                            url.query = Some(String::new());
                            state = FileState::Query;
                        }
                        Some('#') => {
                            url.fragment = Some(String::new());
                            state = FileState::Fragment;
                        }
                        _ => {}
                    }
                } else if let Some(c) = ch {
                    buffer.push(c);
                }
            }
            FileState::Query => {
                if ch.is_none() || ch == Some('#') {
                    url.query = Some(percent_encode_url(&buffer, UrlEncodeSet::SpecialQuery));
                    buffer.clear();
                    if ch == Some('#') {
                        url.fragment = Some(String::new());
                        state = FileState::Fragment;
                    }
                } else if let Some(c) = ch {
                    buffer.push(c);
                }
            }
            FileState::Fragment => {
                if ch.is_none() {
                    url.fragment = Some(percent_encode_url(&buffer, UrlEncodeSet::Fragment));
                    buffer.clear();
                } else if let Some(c) = ch {
                    buffer.push(c);
                }
            }
        }
        if pointer >= n {
            return Some(finish_file_url(&url));
        }
        pointer += 1;
    }
}

fn parse_anchor_href(raw: &str) -> Option<AnchorResolved> {
    let pre = preprocess_url_input(raw);
    let base = with_state(|s| s.page.doc.base_url().clone());
    let scheme = detect_scheme(&pre);
    if scheme.as_deref() == Some("file") || (scheme.is_none() && base.scheme() == "file") {
        return parse_file_url_parts(&pre, &base).map(AnchorResolved::Parts);
    }
    let input = normalize_special_slashes(&pre, &base);
    if let Ok(url) = base.join(&input) {
        return Some(AnchorResolved::Url(normalize_opaque_url(url)));
    }
    parse_xn_fallback(&input).map(AnchorResolved::Parts)
}

fn anchor_resolved(vm: &Vm, node: NodeId) -> Option<AnchorResolved> {
    let raw = attr_string(vm, node, "href")?;
    parse_anchor_href(&raw)
}

fn anchor_href_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(raw) = attr_string(vm, node, "href") else {
        return Ok(str_value(vm, ""));
    };
    match parse_anchor_href(&raw) {
        Some(resolved) => {
            let href = resolved.parts().href;
            Ok(str_value(vm, &href))
        }
        None => Ok(str_value(vm, &raw)),
    }
}

fn anchor_href_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "href", &value);
    Ok(Value::UNDEFINED)
}

attr_string_getter!(anchor_target_get, "target");
attr_string_setter!(anchor_target_set, "target");
attr_string_getter!(anchor_rel_get, "rel");
attr_string_setter!(anchor_rel_set, "rel");
attr_string_getter!(anchor_download_get, "download");
attr_string_setter!(anchor_download_set, "download");
attr_string_getter!(anchor_type_get, "type");
attr_string_setter!(anchor_type_set, "type");

fn anchor_component_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value], which: AnchorPart) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(resolved) = anchor_resolved(vm, node) else {
        let out = match which {
            AnchorPart::Protocol => ":",
            _ => "",
        };
        return Ok(str_value(vm, out));
    };
    let parts = resolved.parts();
    let out = match which {
        AnchorPart::Protocol => parts.protocol,
        AnchorPart::Username => parts.username,
        AnchorPart::Password => parts.password,
        AnchorPart::Host => parts.host,
        AnchorPart::Hostname => parts.hostname,
        AnchorPart::Port => parts.port,
        AnchorPart::Pathname => parts.pathname,
        AnchorPart::Search => parts.search,
        AnchorPart::Hash => parts.hash,
        AnchorPart::Origin => parts.origin,
    };
    Ok(str_value(vm, &out))
}

#[derive(Clone, Copy)]
enum AnchorPart {
    Protocol,
    Username,
    Password,
    Host,
    Hostname,
    Port,
    Pathname,
    Search,
    Hash,
    Origin,
}

macro_rules! anchor_component_getter {
    ($fn_name:ident, $part:ident) => {
        fn $fn_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
            anchor_component_get(vm, host, this, args, AnchorPart::$part)
        }
    };
}

anchor_component_getter!(anchor_protocol_get, Protocol);
anchor_component_getter!(anchor_username_get, Username);
anchor_component_getter!(anchor_password_get, Password);
anchor_component_getter!(anchor_host_get, Host);
anchor_component_getter!(anchor_hostname_get, Hostname);
anchor_component_getter!(anchor_port_get, Port);
anchor_component_getter!(anchor_pathname_get, Pathname);
anchor_component_getter!(anchor_search_get, Search);
anchor_component_getter!(anchor_hash_get, Hash);
anchor_component_getter!(anchor_origin_get, Origin);

fn anchor_apply_url_change(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    raw_value: String,
    change: impl FnOnce(&mut Url, &str),
) {
    let Some(resolved) = anchor_resolved(vm, node) else {
        return;
    };
    let Some(mut url) = resolved.into_url() else {
        return;
    };
    change(&mut url, &raw_value);
    let serialized = url.to_string();
    set_attr_raw(vm, node, "href", &serialized);
    let _ = host;
}

fn anchor_protocol_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        let scheme = value.trim_end_matches(':');
        let _ = url.set_scheme(scheme);
    });
    Ok(Value::UNDEFINED)
}

fn anchor_username_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() || url.host_str().is_none() {
            return;
        }
        let _ = url.set_username(value);
    });
    Ok(Value::UNDEFINED)
}

fn anchor_password_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() || url.host_str().is_none() {
            return;
        }
        let _ = url.set_password(if value.is_empty() { None } else { Some(value) });
    });
    Ok(Value::UNDEFINED)
}

fn anchor_host_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() {
            return;
        }
        let trimmed = value.trim_matches(|c: char| (c as u32) <= 0x20);
        if trimmed.is_empty() {
            let _ = url.set_host(None);
            return;
        }
        let (host_part, port_part) = if trimmed.starts_with('[') {
            match trimmed.find(']') {
                Some(i) => (&trimmed[..=i], trimmed[i + 1..].strip_prefix(':')),
                None => (trimmed, None),
            }
        } else if let Some((h, p)) = trimmed.rsplit_once(':') {
            (h, Some(p))
        } else {
            (trimmed, None)
        };
        if url.set_host(Some(host_part)).is_ok() {
            if let Some(p) = port_part {
                if p.is_empty() {
                    let _ = url.set_port(None);
                } else if let Ok(port) = p.parse::<u16>() {
                    let _ = url.set_port(Some(port));
                }
            }
        }
    });
    Ok(Value::UNDEFINED)
}

fn anchor_hostname_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() {
            return;
        }
        let trimmed = value.trim_matches(|c: char| (c as u32) <= 0x20);
        if trimmed.is_empty() {
            let _ = url.set_host(None);
            return;
        }
        if !trimmed.starts_with('[') && trimmed.contains(':') {
            return;
        }
        let _ = url.set_host(Some(trimmed));
    });
    Ok(Value::UNDEFINED)
}

fn anchor_port_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() || url.host_str().is_none() {
            return;
        }
        if value.is_empty() {
            let _ = url.set_port(None);
        } else if let Ok(port) = value.parse::<u16>() {
            let _ = url.set_port(Some(port));
        }
    });
    Ok(Value::UNDEFINED)
}

fn anchor_pathname_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() {
            return;
        }
        url.set_path(value);
    });
    Ok(Value::UNDEFINED)
}

fn anchor_search_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if value.is_empty() {
            url.set_query(None);
        } else {
            let query = value.strip_prefix('?').unwrap_or(value);
            url.set_query(Some(query));
        }
    });
    Ok(Value::UNDEFINED)
}

fn anchor_hash_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if value.is_empty() {
            url.set_fragment(None);
        } else {
            let frag = value.strip_prefix('#').unwrap_or(value);
            url.set_fragment(Some(frag));
        }
    });
    Ok(Value::UNDEFINED)
}

fn anchor_to_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    anchor_href_get(vm, host, this, args)
}

// HTMLBaseElement href/target reflect content attributes.
attr_string_getter!(base_href_get, "href");
attr_string_setter!(base_href_set, "href");
attr_string_getter!(base_target_get, "target");
attr_string_setter!(base_target_set, "target");

// ---------------------------------------------------------------------------
// HTMLLinkElement / HTMLScriptElement / HTMLStyleElement
// ---------------------------------------------------------------------------

fn split_css_rules(css: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (idx, ch) in css.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth <= 0 {
                    let end = idx + ch.len_utf8();
                    let rule = css[start..end].trim();
                    if !rule.is_empty() {
                        rules.push(rule.to_owned());
                    }
                    start = end;
                    depth = 0;
                }
            }
            _ => {}
        }
    }
    if start < css.len() {
        let rest = css[start..].trim();
        if !rest.is_empty() {
            rules.push(rest.to_owned());
        }
    }
    rules
}

fn style_sheet_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    href: Option<String>,
    css: &str,
    disabled: bool,
) -> Value {
    let rules = split_css_rules(css);
    let (handle, proto) = with_state_mut(|s| {
        let handle = s.host_objs.alloc(HostObjData::StyleSheet {
            owner: Some(node),
            href,
            disabled,
            rules,
        });
        (handle, s.protos.css_style_sheet)
    });
    Value::from_object(alloc_host_with_proto(vm, handle, proto))
}

fn style_sheet_for(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
    is_style: bool,
) -> Value {
    if let Some(cached) = get_internal(vm, host, this, "__ks_sheet") {
        if cached.is_object() {
            return cached;
        }
    }
    let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
    let (href, css) = if is_style {
        let css = with_state(|s| s.page.text_content(node));
        (None, css)
    } else {
        let href = attr_string(vm, node, "href");
        let resolved = href.as_deref().map(|raw| {
            with_state(|s| s.resolve_url(raw))
                .map(|u| u.to_string())
                .unwrap_or_else(|| raw.to_owned())
        });
        let css = if let Some(ref url) = resolved {
            match with_state_mut(|s| s.fetch_resource("GET", url)) {
                Some(resp) if resp.status < 400 => String::from_utf8_lossy(&resp.body).into_owned(),
                _ => String::new(),
            }
        } else {
            String::new()
        };
        (resolved, css)
    };
    let sheet = style_sheet_object(vm, host, node, href, &css, disabled);
    set_internal(vm, host, this, "__ks_sheet", sheet);
    sheet
}

fn link_href_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let href = resolve_url_attr(vm, node, "href");
    Ok(str_value(vm, &href))
}
fn link_href_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "href", &value);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(link_rel_get, "rel");
attr_string_setter!(link_rel_set, "rel");
attr_string_getter!(link_as_get, "as");
attr_string_setter!(link_as_set, "as");
attr_string_getter!(link_media_get, "media");
attr_string_setter!(link_media_set, "media");
attr_string_getter!(link_type_get, "type");
attr_string_setter!(link_type_set, "type");
attr_string_getter!(link_cross_origin_get, "crossorigin");
attr_string_setter!(link_cross_origin_set, "crossorigin");
attr_string_getter!(link_integrity_get, "integrity");
attr_string_setter!(link_integrity_set, "integrity");

fn link_disabled_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
    Ok(if disabled { Value::TRUE } else { Value::FALSE })
}
fn link_disabled_set(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let disabled = arg_bool(vm, args, 0);
    with_state_mut(|s| {
        s.page.doc.set_stylesheet_disabled(node, disabled);
        s.page.mark_mutated();
    });
    Ok(Value::UNDEFINED)
}
fn link_sheet_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(style_sheet_for(vm, host, this, node, false))
}

fn script_src_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = resolve_url_attr(vm, node, "src");
    Ok(str_value(vm, &src))
}
fn script_src_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "src", &value);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(script_type_get, "type");
attr_string_setter!(script_type_set, "type");
bool_attr_getter!(script_async_get, "async");
bool_attr_setter!(script_async_set, "async");
bool_attr_getter!(script_defer_get, "defer");
bool_attr_setter!(script_defer_set, "defer");
bool_attr_getter!(script_no_module_get, "nomodule");
bool_attr_setter!(script_no_module_set, "nomodule");
attr_string_getter!(script_cross_origin_get, "crossorigin");
attr_string_setter!(script_cross_origin_set, "crossorigin");
attr_string_getter!(script_integrity_get, "integrity");
attr_string_setter!(script_integrity_set, "integrity");
attr_string_getter!(script_charset_get, "charset");
attr_string_setter!(script_charset_set, "charset");
fn script_text_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}
fn script_text_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = str_of(vm, host, arg(args, 0));
    with_state_mut(|s| s.page.set_text_content(node, &text));
    Ok(Value::UNDEFINED)
}

attr_string_getter!(style_media_get, "media");
attr_string_setter!(style_media_set, "media");
attr_string_getter!(style_type_get, "type");
attr_string_setter!(style_type_set, "type");
fn style_disabled_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
    Ok(if disabled { Value::TRUE } else { Value::FALSE })
}
fn style_disabled_set(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let disabled = arg_bool(vm, args, 0);
    with_state_mut(|s| {
        s.page.doc.set_stylesheet_disabled(node, disabled);
        s.page.mark_mutated();
    });
    Ok(Value::UNDEFINED)
}
fn style_sheet_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(style_sheet_for(vm, host, this, node, true))
}

// ---------------------------------------------------------------------------
// HTMLImageElement
// ---------------------------------------------------------------------------

fn image_replaced_info(vm: &Vm, node: NodeId) -> Option<(f32, f32, bool, bool)> {
    with_state(|s| {
        s.page.doc.element(node).and_then(|el| el.replaced()).and_then(|data| match data {
            ReplacedData::Image(img) => Some((
                img.natural_width,
                img.natural_height,
                img.loaded,
                img.failed,
            )),
            _ => None,
        })
    })
}

fn image_src_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = resolve_url_attr(vm, node, "src");
    Ok(str_value(vm, &src))
}
fn image_src_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "src", &value);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(image_alt_get, "alt");
attr_string_setter!(image_alt_set, "alt");
attr_string_getter!(image_srcset_get, "srcset");
attr_string_setter!(image_srcset_set, "srcset");
attr_string_getter!(image_sizes_get, "sizes");
attr_string_setter!(image_sizes_set, "sizes");
attr_string_getter!(image_name_get, "name");
attr_string_setter!(image_name_set, "name");
attr_string_getter!(object_name_get, "name");
attr_string_setter!(object_name_set, "name");
attr_string_getter!(embed_name_get, "name");
attr_string_setter!(embed_name_set, "name");
attr_string_getter!(image_loading_get, "loading");
attr_string_setter!(image_loading_set, "loading");
attr_string_getter!(image_decoding_get, "decoding");
attr_string_setter!(image_decoding_set, "decoding");

fn image_width_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(raw) = attr_string(vm, node, "width")
        && let Ok(n) = raw.trim().parse::<i32>()
    {
        return Ok(Value::from_i32(n));
    }
    let natural = image_replaced_info(vm, node).map(|i| i.0).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(natural)))
}
fn image_width_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_i32(vm, host, args, 0);
    set_attr_raw(vm, node, "width", &n.to_string());
    Ok(Value::UNDEFINED)
}
fn image_height_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(raw) = attr_string(vm, node, "height")
        && let Ok(n) = raw.trim().parse::<i32>()
    {
        return Ok(Value::from_i32(n));
    }
    let natural = image_replaced_info(vm, node).map(|i| i.1).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(natural)))
}
fn image_height_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_i32(vm, host, args, 0);
    set_attr_raw(vm, node, "height", &n.to_string());
    Ok(Value::UNDEFINED)
}
fn image_complete_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = attr_string(vm, node, "src").unwrap_or_default();
    if src.is_empty() {
        return Ok(Value::TRUE);
    }
    if let Some((_, _, loaded, failed)) = image_replaced_info(vm, node) {
        return Ok(if loaded || failed { Value::TRUE } else { Value::FALSE });
    }
    let resolved = resolve_url_attr(vm, node, "src");
    let preloaded = with_state(|s| s.preloaded_resources.contains_key(&resolved));
    Ok(if preloaded { Value::TRUE } else { Value::FALSE })
}
fn image_natural_width_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let w = image_replaced_info(vm, node).map(|i| i.0).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(w)))
}
fn image_natural_height_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let h = image_replaced_info(vm, node).map(|i| i.1).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(h)))
}
fn image_current_src_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = resolve_url_attr(vm, node, "src");
    Ok(str_value(vm, &src))
}
fn image_decode(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(resolved_promise(vm, host, Value::UNDEFINED))
}

fn image_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("img")));
    if args.first().is_some_and(|v| !v.is_undefined()) {
        let w = arg_u32(vm, host, args, 0);
        set_attr_raw(vm, node, "width", &w.to_string());
    }
    if args.get(1).is_some_and(|v| !v.is_undefined()) {
        let h = arg_u32(vm, host, args, 1);
        set_attr_raw(vm, node, "height", &h.to_string());
    }
    Ok(wrap_node(vm, node))
}

fn option_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("option")));
    if args.first().is_some_and(|v| !v.is_undefined()) {
        let text = arg_str(vm, host, args, 0);
        with_state_mut(|s| s.page.set_text_content(node, &text));
    }
    if args.get(1).is_some_and(|v| !v.is_undefined()) {
        let value = arg_str(vm, host, args, 1);
        set_attr_raw(vm, node, "value", &value);
    }
    if arg_bool(vm, args, 2) {
        set_attr_raw(vm, node, "selected", "");
    }
    if arg_bool(vm, args, 3) {
        set_attr_raw(vm, node, "selected", "");
    }
    Ok(wrap_node(vm, node))
}

fn audio_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("audio")));
    if args.first().is_some_and(|v| !v.is_undefined()) {
        let src = arg_str(vm, host, args, 0);
        set_attr_raw(vm, node, "src", &src);
    }
    Ok(wrap_node(vm, node))
}

// ---------------------------------------------------------------------------
// HTMLIFrameElement / HTMLTemplateElement / HTMLLabelElement / HTMLMetaElement
// ---------------------------------------------------------------------------

fn iframe_src_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = resolve_url_attr(vm, node, "src");
    Ok(str_value(vm, &src))
}
fn iframe_src_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "src", &value);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(iframe_name_get, "name");
attr_string_setter!(iframe_name_set, "name");
attr_string_getter!(iframe_allow_get, "allow");
attr_string_setter!(iframe_allow_set, "allow");
attr_string_getter!(iframe_width_get, "width");
attr_string_setter!(iframe_width_set, "width");
attr_string_getter!(iframe_height_get, "height");
attr_string_setter!(iframe_height_set, "height");
fn attr_token_list_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    attr: &'static str,
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let key = format!("__ks_tl_{attr}");
    if let Some(v) = get_internal(vm, host, this, &key)
        && v.is_object()
    {
        return Ok(v);
    }
    let proto = with_state(|s| s.protos.dom_token_list);
    let h = with_state_mut(|s| s.host_objs.alloc(HostObjData::TokenList { node, attr }));
    let val = Value::from_object(alloc_host_with_proto(vm, h, proto));
    set_internal(vm, host, this, &key, val);
    Ok(val)
}

fn attr_token_list_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    attr: &'static str,
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, attr, &value);
    Ok(Value::UNDEFINED)
}

fn iframe_sandbox_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    attr_token_list_get(vm, host, this, "sandbox")
}
fn iframe_sandbox_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    attr_token_list_set(vm, host, this, args, "sandbox")
}
fn iframe_content_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(doc) = get_internal(vm, host, this, "__ks_iframe_document") {
        return Ok(doc);
    }
    let doc_node = with_state_mut(|s| s.page.doc.create_node(NodeKind::Document));
    let doc_val = wrap_node(vm, doc_node);
    set_internal(vm, host, doc_val, "__ks_detached_document", Value::TRUE);
    let ct = str_value(vm, "text/html");
    set_internal(vm, host, doc_val, "__ks_content_type", ct);
    set_internal(vm, host, this, "__ks_iframe_document", doc_val);
    Ok(doc_val)
}

fn validate_iframe_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: &str,
) -> Result<String, JsError> {
    match with_state(|s| s.resolve_url(input)) {
        Some(url) => Ok(url.to_string()),
        None => Err(throw_dom_exception(vm, host, "SyntaxError", "Invalid URL")),
    }
}

fn iframe_content_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if !is_connected(vm, node) {
        return Ok(Value::NULL);
    }
    if let Some(win) = get_internal(vm, host, this, "__ks_iframe_window") {
        return Ok(win);
    }
    let proto = hidden_proto(vm, "__ks_iframe_window_proto");
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let win = Value::from_object(id);
    set_internal(vm, host, win, "__ks_iframe_host", this);
    set_internal(vm, host, this, "__ks_iframe_window", win);
    Ok(win)
}

fn iframe_window_document_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(host_el) = get_internal(vm, host, this, "__ks_iframe_host") else {
        return Ok(Value::NULL);
    };
    iframe_content_document(vm, host, host_el, &[])
}

fn ensure_ctor_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctor: Value, name: &str) {
    if !ctor.is_object() {
        return;
    }
    let current = get_prop(vm, host, ctor, "name").unwrap_or(Value::UNDEFINED);
    if current.is_string() {
        let text = with_js_str(vm, current, |s| s.to_owned());
        if text == name {
            return;
        }
    }
    let name_val = str_value(vm, name);
    let key = intern_js_str(vm, "name");
    let desc = PropDesc::data(name_val, false, false, true);
    let _ = wind::vm::define_own_property(vm, host, ctor, key, &desc);
}

fn iframe_window_dom_exception_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let ctor = global_value(vm, host, "DOMException");
    ensure_ctor_name(vm, host, ctor, "DOMException");
    Ok(ctor)
}

macro_rules! iframe_global_getter {
    ($fn_name:ident, $global:literal) => {
        fn $fn_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
            Ok(global_value(vm, host, $global))
        }
    };
}

macro_rules! iframe_global_method {
    ($fn_name:ident, $global:literal) => {
        fn $fn_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
            let func = global_value(vm, host, $global);
            if !wind::vm::is_callable(vm, func) {
                return Ok(Value::UNDEFINED);
            }
            let global_this = vm.global_object.map(Value::from_object).unwrap_or(Value::UNDEFINED);
            vm.call_value(func, global_this, args, host)
        }
    };
}

iframe_global_getter!(iframe_win_object, "Object");
iframe_global_getter!(iframe_win_type_error, "TypeError");
iframe_global_getter!(iframe_win_proxy, "Proxy");
iframe_global_getter!(iframe_win_event_target, "EventTarget");
iframe_global_getter!(iframe_win_event, "Event");
iframe_global_getter!(iframe_win_node, "Node");
iframe_global_getter!(iframe_win_element, "Element");
iframe_global_getter!(iframe_win_document_ctor, "Document");
iframe_global_getter!(iframe_win_node_filter, "NodeFilter");
iframe_global_getter!(iframe_win_window, "window");
iframe_global_method!(iframe_win_add_event_listener, "addEventListener");
iframe_global_method!(iframe_win_remove_event_listener, "removeEventListener");
iframe_global_method!(iframe_win_dispatch_event, "dispatchEvent");
iframe_global_method!(iframe_win_post_message, "postMessage");
iframe_global_method!(iframe_win_report_error, "reportError");
iframe_global_method!(iframe_win_set_timeout, "setTimeout");
iframe_global_method!(iframe_win_clear_timeout, "clearTimeout");

fn new_iframe_location_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: Value,
) -> Value {
    let proto = hidden_proto(vm, "__ks_iframe_location_proto");
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let loc = Value::from_object(id);
    if let Some(host_el) = get_internal(vm, host, window, "__ks_iframe_host") {
        set_internal(vm, host, loc, "__ks_iframe_host", host_el);
    }
    set_internal(vm, host, window, "__ks_iframe_location", loc);
    loc
}

fn iframe_window_location_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(loc) = get_internal(vm, host, this, "__ks_iframe_location") {
        return Ok(loc);
    }
    Ok(new_iframe_location_object(vm, host, this))
}

fn iframe_location_href_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(href) = get_internal(vm, host, this, "__ks_iframe_href") {
        return Ok(href);
    }
    Ok(str_value(vm, "about:blank"))
}

fn iframe_location_href_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = str_of(vm, host, arg(args, 0));
    let url = validate_iframe_url(vm, host, &input)?;
    let href = str_value(vm, &url);
    set_internal(vm, host, this, "__ks_iframe_href", href);
    Ok(Value::UNDEFINED)
}

fn iframe_window_location_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = str_of(vm, host, arg(args, 0));
    let url = validate_iframe_url(vm, host, &input)?;
    let href = str_value(vm, &url);
    let loc = match get_internal(vm, host, this, "__ks_iframe_location") {
        Some(loc) => loc,
        None => new_iframe_location_object(vm, host, this),
    };
    set_internal(vm, host, loc, "__ks_iframe_href", href);
    Ok(Value::UNDEFINED)
}

fn iframe_location_assign(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    iframe_location_href_set(vm, host, this, args)
}

fn iframe_location_reload(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn iframe_location_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    iframe_location_href_get(vm, host, this, args)
}

fn template_content_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let content = with_state_mut(|s| {
        if let Some(frag) = s.page.template_content(node) {
            return frag;
        }
        let frag = s.page.create_document_fragment();
        s.page.doc.set_template_contents(node, Some(frag));
        frag
    });
    Ok(wrap_node(vm, content))
}

fn output_html_for_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    attr_token_list_get(vm, host, this, "for")
}
fn output_html_for_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    attr_token_list_set(vm, host, this, args, "for")
}
fn link_sizes_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    attr_token_list_get(vm, host, this, "sizes")
}
fn link_sizes_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    attr_token_list_set(vm, host, this, args, "sizes")
}

fn label_html_for_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(attr_reflect_get(vm, node, "for"))
}
fn label_html_for_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "for", &value);
    Ok(Value::UNDEFINED)
}
fn label_control_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(id) = attr_string(vm, node, "for")
        && let Some(target) = with_state(|s| s.page.doc.get_element_by_id(&id))
    {
        return Ok(wrap_node(vm, target));
    }
    let root = with_state(|s| s.page.document_root());
    let all = with_state(|s| s.page.get_elements_by_tag_name(node, "*"));
    for candidate in all {
        let tag = element_tag(vm, candidate);
        if matches!(tag.as_str(), "input" | "select" | "textarea" | "button" | "meter" | "output" | "progress") {
            let _ = root;
            return Ok(wrap_node(vm, candidate));
        }
    }
    Ok(Value::NULL)
}

attr_string_getter!(meta_name_get, "name");
attr_string_setter!(meta_name_set, "name");
attr_string_getter!(meta_content_get, "content");
attr_string_setter!(meta_content_set, "content");
attr_string_getter!(meta_http_equiv_get, "http-equiv");
attr_string_setter!(meta_http_equiv_set, "http-equiv");

// ---------------------------------------------------------------------------
// HTMLCanvasElement
// ---------------------------------------------------------------------------

fn canvas_width_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let w = attr_string(vm, node, "width")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(300);
    Ok(Value::from_i32(w))
}
fn canvas_width_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_u32(vm, host, args, 0);
    set_attr_raw(vm, node, "width", &n.to_string());
    Ok(Value::UNDEFINED)
}
fn canvas_height_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let h = attr_string(vm, node, "height")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(150);
    Ok(Value::from_i32(h))
}
fn canvas_height_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_u32(vm, host, args, 0);
    set_attr_raw(vm, node, "height", &n.to_string());
    Ok(Value::UNDEFINED)
}

fn context_measure_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = arg_str(vm, host, args, 0);
    let width = text.chars().count() as f64 * 6.0;
    Ok(make_plain_object(vm, host, &[("width", Value::from_number(width))]))
}

fn context_get_image_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let w = arg_u32(vm, host, args, 2);
    let h = arg_u32(vm, host, args, 3);
    let data = make_js_array(vm, host, &[], None);
    Ok(make_plain_object(
        vm,
        host,
        &[
            ("width", Value::from_u32(w)),
            ("height", Value::from_u32(h)),
            ("data", data),
        ],
    ))
}

fn context_gradient_add_stop(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn context_gradient_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let obj = make_plain_object(vm, host, &[]);
    if let Some(id) = obj.as_object() {
        install_method(vm, host, id, "addColorStop", context_gradient_add_stop);
    }
    Ok(obj)
}

fn context_return_self(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(this)
}

fn canvas_get_context(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let ty = arg_str(vm, host, args, 0).to_ascii_lowercase();
    if !ty.starts_with("2d") {
        return Ok(Value::NULL);
    }
    if let Some(cached) = get_internal(vm, host, this, "__ks_ctx_2d")
        && cached.is_object()
    {
        return Ok(cached);
    }
    let fill_style = str_value(vm, "#000000");
    let stroke_style = str_value(vm, "#000000");
    let font = str_value(vm, "10px sans-serif");
    let gco = str_value(vm, "source-over");
    let text_align = str_value(vm, "start");
    let text_baseline = str_value(vm, "alphabetic");
    let line_cap = str_value(vm, "butt");
    let line_join = str_value(vm, "miter");
    let shadow_color = str_value(vm, "rgba(0, 0, 0, 0)");
    let ctx = make_plain_object(
        vm,
        host,
        &[
            ("canvas", this),
            ("fillStyle", fill_style),
            ("strokeStyle", stroke_style),
            ("lineWidth", Value::from_number(1.0)),
            ("font", font),
            ("globalAlpha", Value::from_number(1.0)),
            ("globalCompositeOperation", gco),
            ("textAlign", text_align),
            ("textBaseline", text_baseline),
            ("lineCap", line_cap),
            ("lineJoin", line_join),
            ("shadowBlur", Value::from_number(0.0)),
            ("shadowColor", shadow_color),
        ],
    );
    if let Some(id) = ctx.as_object() {
        for method in [
            "save",
            "restore",
            "scale",
            "rotate",
            "translate",
            "transform",
            "setTransform",
            "resetTransform",
            "clearRect",
            "fillRect",
            "strokeRect",
            "beginPath",
            "closePath",
            "moveTo",
            "lineTo",
            "bezierCurveTo",
            "quadraticCurveTo",
            "arc",
            "arcTo",
            "rect",
            "fill",
            "stroke",
            "clip",
            "fillText",
            "strokeText",
            "drawImage",
            "setLineDash",
        ] {
            install_method(vm, host, id, method, noop_method);
        }
        install_method(vm, host, id, "measureText", context_measure_text);
        install_method(vm, host, id, "getImageData", context_get_image_data);
        install_method(vm, host, id, "createImageData", context_get_image_data);
        install_method(vm, host, id, "createLinearGradient", context_gradient_ctor);
        install_method(vm, host, id, "createRadialGradient", context_gradient_ctor);
        install_method(vm, host, id, "createPattern", context_gradient_ctor);
        install_method(vm, host, id, "getLineDash", context_return_self);
    }
    set_internal(vm, host, this, "__ks_ctx_2d", ctx);
    Ok(ctx)
}

// ---------------------------------------------------------------------------
// HTMLMediaElement / HTMLVideoElement / HTMLAudioElement / HTMLDialogElement / HTMLDetailsElement
// ---------------------------------------------------------------------------

fn media_src_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = resolve_url_attr(vm, node, "src");
    Ok(str_value(vm, &src))
}
fn media_src_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "src", &value);
    Ok(Value::UNDEFINED)
}
fn media_paused_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let paused = get_internal(vm, host, this, "__ks_paused")
        .map(|v| bool_of(vm, v))
        .unwrap_or(true);
    Ok(if paused { Value::TRUE } else { Value::FALSE })
}
bool_attr_getter!(media_muted_get, "muted");
bool_attr_setter!(media_muted_set, "muted");
fn media_current_time_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let t = get_internal(vm, host, this, "__ks_current_time")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0);
    Ok(Value::from_number(t))
}
fn media_current_time_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let t = arg_f64(vm, host, args, 0).max(0.0);
    set_internal(vm, host, this, "__ks_current_time", Value::from_number(t));
    Ok(Value::UNDEFINED)
}
fn media_duration_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let d = get_internal(vm, host, this, "__ks_duration")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(f64::NAN);
    Ok(Value::from_number(d))
}
fn media_volume_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let v = get_internal(vm, host, this, "__ks_volume")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(1.0);
    Ok(Value::from_number(v))
}
fn media_volume_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let v = arg_f64(vm, host, args, 0).clamp(0.0, 1.0);
    set_internal(vm, host, this, "__ks_volume", Value::from_number(v));
    Ok(Value::UNDEFINED)
}
fn media_ready_state_get(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::from_i32(0))
}
fn media_play(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    set_internal(vm, host, this, "__ks_paused", Value::FALSE);
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        dispatch_simple_event(vm, host, node, "play", false, false);
        dispatch_simple_event(vm, host, node, "playing", false, false);
    }
    Ok(resolved_promise(vm, host, Value::UNDEFINED))
}
fn media_pause(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    set_internal(vm, host, this, "__ks_paused", Value::TRUE);
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        dispatch_simple_event(vm, host, node, "pause", false, false);
    }
    Ok(Value::UNDEFINED)
}
fn media_load(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        dispatch_simple_event(vm, host, node, "loadstart", false, false);
    }
    Ok(Value::UNDEFINED)
}
fn media_can_play_type(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let ty = arg_str(vm, host, args, 0);
    let result = if ty.trim().is_empty() || !ty.contains('/') {
        ""
    } else {
        "maybe"
    };
    Ok(str_value(vm, result))
}

bool_attr_getter!(dialog_open_get, "open");
bool_attr_setter!(dialog_open_set, "open");
fn dialog_show(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    set_attr_raw(vm, node, "open", "");
    Ok(Value::UNDEFINED)
}
fn dialog_show_modal(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    set_attr_raw(vm, node, "open", "");
    set_internal(vm, host, this, "__ks_modal", Value::TRUE);
    Ok(Value::UNDEFINED)
}
fn dialog_close(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    remove_attr_raw(vm, node, "open");
    set_internal(vm, host, this, "__ks_modal", Value::FALSE);
    dispatch_simple_event(vm, host, node, "close", false, false);
    Ok(Value::UNDEFINED)
}

bool_attr_getter!(details_open_get, "open");
bool_attr_setter!(details_open_set, "open");

// ---------------------------------------------------------------------------
// Document
// ---------------------------------------------------------------------------

fn doc_root_for_this(vm: &Vm, this: Value) -> NodeId {
    WaveWindState::unwrap_node(vm, this)
        .unwrap_or_else(|| with_state(|s| s.page.document_root()))
}

fn doc_document_element(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let node = with_state(|s| s.page.document_element_of(root));
    Ok(wrap_opt(vm, node))
}
fn doc_head(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let node = with_state(|s| s.page.head_element_of(root));
    Ok(wrap_opt(vm, node))
}
fn doc_body(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let node = with_state(|s| s.page.body_element_of(root));
    Ok(wrap_opt(vm, node))
}
fn doc_doctype(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let node = with_state(|s| {
        s.page
            .child_nodes(root)
            .into_iter()
            .find(|&n| {
                s.page
                    .doc
                    .links(n)
                    .is_some_and(|l| l.kind == NodeKind::DocumentType)
            })
    });
    Ok(wrap_opt(vm, node))
}
/// Collapses ASCII whitespace runs to a single space and trims the ends.
fn collapse_ascii_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if matches!(ch, '\t' | '\n' | '\x0C' | '\r' | ' ') {
            pending_space = true;
        } else {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        }
    }
    out
}

fn element_ns_and_name(vm: &Vm, node: NodeId) -> (Option<NamespaceId>, String) {
    with_state(|s| {
        let ns = s.page.namespace(node);
        let name = s.page.local_name(node).map(|n| n.to_string()).unwrap_or_default();
        (ns, name)
    })
}

fn doc_title_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let Some(de) = with_state(|s| s.page.document_element_of(root)) else {
        return Ok(str_value(vm, ""));
    };
    let (de_ns, de_name) = element_ns_and_name(vm, de);
    if de_ns == Some(NamespaceId::Html) && de_name == "html" {
        if let Some(head) = with_state(|s| s.page.head_element_of(root)) {
            for child in element_children_of(vm, head) {
                let (ns, name) = element_ns_and_name(vm, child);
                if ns == Some(NamespaceId::Html) && name == "title" {
                    let text = with_state(|s| s.page.text_content(child));
                    return Ok(str_value(vm, &collapse_ascii_whitespace(&text)));
                }
            }
        }
        return Ok(str_value(vm, ""));
    }
    if de_ns == Some(NamespaceId::Svg) {
        if de_name == "svg" {
            for child in element_children_of(vm, de) {
                let (ns, name) = element_ns_and_name(vm, child);
                if ns == Some(NamespaceId::Svg) && name == "title" {
                    let text = with_state(|s| s.page.text_content(child));
                    return Ok(str_value(vm, &collapse_ascii_whitespace(&text)));
                }
            }
            return Ok(str_value(vm, ""));
        }
        let titles = with_state(|s| s.page.get_elements_by_tag_name(root, "title"));
        for node in titles {
            let (ns, name) = element_ns_and_name(vm, node);
            if ns == Some(NamespaceId::Html) && name == "title" {
                let text = with_state(|s| s.page.text_content(node));
                return Ok(str_value(vm, &collapse_ascii_whitespace(&text)));
            }
        }
    }
    Ok(str_value(vm, ""))
}

fn doc_title_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let title = str_of(vm, host, arg(args, 0));
    let root = doc_root_for_this(vm, this);
    let Some(de) = with_state(|s| s.page.document_element_of(root)) else {
        return Ok(Value::UNDEFINED);
    };
    let (de_ns, de_name) = element_ns_and_name(vm, de);
    if de_ns == Some(NamespaceId::Html) && de_name == "html" {
        let Some(head) = with_state(|s| s.page.head_element_of(root)) else {
            return Ok(Value::UNDEFINED);
        };
        let mut existing = None;
        for child in element_children_of(vm, head) {
            let (ns, name) = element_ns_and_name(vm, child);
            if ns == Some(NamespaceId::Html) && name == "title" {
                existing = Some(child);
                break;
            }
        }
        let title_node = existing.unwrap_or_else(|| {
            with_state_mut(|s| {
                let el = s
                    .page
                    .doc
                    .create_element(LocalName::from("title"), NamespaceId::Html, None);
                s.page.doc.append_child(head, el);
                el
            })
        });
        with_state_mut(|s| s.page.set_text_content(title_node, &title));
        return Ok(Value::UNDEFINED);
    }
    if de_ns == Some(NamespaceId::Svg) && de_name == "svg" {
        let mut existing = None;
        for child in element_children_of(vm, de) {
            let (ns, name) = element_ns_and_name(vm, child);
            if ns == Some(NamespaceId::Svg) && name == "title" {
                existing = Some(child);
                break;
            }
        }
        let title_node = existing.unwrap_or_else(|| {
            with_state_mut(|s| {
                let el = s
                    .page
                    .doc
                    .create_element(LocalName::from("title"), NamespaceId::Svg, None);
                let first = s.page.first_child(de);
                s.page.insert_before(de, el, first);
                el
            })
        });
        with_state_mut(|s| s.page.set_text_content(title_node, &title));
    }
    Ok(Value::UNDEFINED)
}
fn doc_url_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if get_internal(vm, host, this, "__ks_detached_document").is_some() {
        return Ok(str_value(vm, "about:blank"));
    }
    let url = with_state(|s| s.url.to_string());
    Ok(str_value(vm, &url))
}
fn doc_base_uri(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if get_internal(vm, host, this, "__ks_detached_document").is_some() {
        return Ok(str_value(vm, "about:blank"));
    }
    let url = with_state(|s| s.page.doc.base_url().to_string());
    Ok(str_value(vm, &url))
}
fn doc_domain_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let host = with_state(|s| s.url.host_str().unwrap_or("").to_owned());
    Ok(str_value(vm, &host))
}
fn doc_referrer_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let referrer = with_state(|s| s.referrer.clone());
    Ok(str_value(vm, &referrer))
}
fn doc_cookie_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let cookie = with_state(|s| s.cookie.clone());
    Ok(str_value(vm, &cookie))
}
fn doc_cookie_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = arg_str(vm, host, args, 0);
    with_state_mut(|s| {
        if s.cookie.is_empty() {
            s.cookie = value;
        } else if !value.is_empty() {
            s.cookie.push_str("; ");
            s.cookie.push_str(&value);
        }
    });
    Ok(Value::UNDEFINED)
}
fn doc_ready_state(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let state = with_state(|s| s.ready_state);
    Ok(str_value(vm, state))
}
fn doc_current_script(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let script = with_state(|s| s.current_script);
    Ok(wrap_opt(vm, script))
}
fn doc_default_view(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if get_internal(vm, host, this, "__ks_detached_document").is_some() {
        return Ok(Value::NULL);
    }
    Ok(vm
        .global_object
        .map_or(Value::NULL, Value::from_object))
}
fn doc_location(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if get_internal(vm, host, this, "__ks_detached_document").is_some() {
        return Ok(Value::NULL);
    }
    let loc = with_state(|s| s.location_obj);
    Ok(loc.map_or(Value::NULL, Value::from_object))
}
fn doc_active_element(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let active = with_state(|s| s.page.active_element());
    Ok(wrap_opt(vm, active))
}
fn doc_scrolling_element(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = with_state(|s| s.page.document_element());
    Ok(wrap_opt(vm, node))
}
fn doc_style_sheets(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let root = with_state(|s| s.page.document_root());
    let mut items = Vec::new();
    let styles = with_state(|s| s.page.get_elements_by_tag_name(root, "style"));
    for node in styles {
        let css = with_state(|s| s.page.text_content(node));
        let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
        items.push(style_sheet_object(vm, host, node, None, &css, disabled));
    }
    let links = with_state(|s| s.page.get_elements_by_tag_name(root, "link"));
    for node in links {
        let rel = attr_string(vm, node, "rel").unwrap_or_default();
        if !rel
            .split_ascii_whitespace()
            .any(|t| t.eq_ignore_ascii_case("stylesheet"))
        {
            continue;
        }
        let href = attr_string(vm, node, "href").map(|raw| {
            with_state(|s| s.resolve_url(&raw))
                .map(|u| u.to_string())
                .unwrap_or(raw)
        });
        let css = if let Some(ref url) = href {
            match with_state_mut(|s| s.fetch_resource("GET", url)) {
                Some(resp) if resp.status < 400 => String::from_utf8_lossy(&resp.body).into_owned(),
                _ => String::new(),
            }
        } else {
            String::new()
        };
        let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
        items.push(style_sheet_object(vm, host, node, href, &css, disabled));
    }
    Ok(make_js_array(vm, host, &items, None))
}

fn doc_live_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    key: &str,
    kind: &str,
    named: bool,
    collection: bool,
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let (obj, created) = match get_internal(vm, host, this, key) {
        Some(v) if v.is_object() => {
            let stored_root = get_internal(vm, host, v, "__ks_col_root")
                .and_then(|r| r.as_f64())
                .unwrap_or(0.0) as u32;
            if stored_root != root.raw() {
                set_internal(vm, host, v, "__ks_col_root", Value::from_number(root.raw() as f64));
                set_internal(vm, host, v, "__ks_col_epoch", Value::from_number(-1.0));
                (v, true)
            } else {
                (v, false)
            }
        }
        _ => {
            let v = make_collection_object(vm, collection);
            set_internal(vm, host, this, key, v);
            let kind_val = str_value(vm, kind);
            set_internal(vm, host, v, "__ks_col_kind", kind_val);
            set_internal(vm, host, v, "__ks_col_root", Value::from_number(root.raw() as f64));
            set_internal(
                vm,
                host,
                v,
                "__ks_col_named",
                if named { Value::TRUE } else { Value::FALSE },
            );
            set_internal(vm, host, v, "__ks_col_epoch", Value::from_number(-1.0));
            (v, true)
        }
    };
    if created {
        collection_refresh_if_stale(vm, host, obj)?;
    }
    Ok(obj)
}

fn doc_scripts(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    doc_live_collection(vm, host, this, "__ks_col_scripts", "scripts", true, true)
}
fn doc_images(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    doc_live_collection(vm, host, this, "__ks_col_images", "images", true, true)
}
fn doc_links(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    doc_live_collection(vm, host, this, "__ks_col_links", "links", true, true)
}
fn doc_forms(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    doc_live_collection(vm, host, this, "__ks_col_forms", "forms", true, true)
}
fn doc_embeds(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    doc_live_collection(vm, host, this, "__ks_col_embeds", "embeds", true, true)
}
fn doc_character_set(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(str_value(vm, "UTF-8"))
}
fn doc_content_type(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if let Some(v) = get_internal(vm, host, this, "__ks_content_type")
        && v.is_string()
    {
        return Ok(v);
    }
    Ok(str_value(vm, "text/html"))
}
fn doc_compat_mode(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if get_internal(vm, host, this, "__ks_detached_document").is_some() {
        return Ok(str_value(vm, "CSS1Compat"));
    }
    let quirks = with_state(|s| s.page.doc.is_quirks_mode());
    Ok(str_value(vm, if quirks { "BackCompat" } else { "CSS1Compat" }))
}
fn doc_dir_get(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let dir = with_state(|s| s.page.document_element())
        .and_then(|el| attr_string(vm, el, "dir"))
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "ltr".to_owned());
    Ok(str_value(vm, &dir))
}
fn doc_dir_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let dir = arg_str(vm, host, args, 0);
    if let Some(el) = with_state(|s| s.page.document_element()) {
        set_attr_raw(vm, el, "dir", &dir);
    }
    Ok(Value::UNDEFINED)
}
fn doc_design_mode(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(str_value(vm, "off"))
}
fn doc_false(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::FALSE)
}
fn doc_true(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::TRUE)
}

fn script_supports(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let Some(first) = args.first().copied() else {
        return Ok(Value::FALSE);
    };
    let text = str_of(vm, host, first);
    Ok(if matches!(text.as_str(), "classic" | "module" | "importmap") {
        Value::TRUE
    } else {
        Value::FALSE
    })
}
fn doc_visible_state(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(str_value(vm, "visible"))
}
fn doc_fullscreen_element(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(get_internal(vm, host, this, "__ks_fullscreen_element").unwrap_or(Value::NULL))
}
fn doc_pointer_lock_element(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::NULL)
}

fn is_name_start_char(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == ':' || !c.is_ascii()
}

fn validate_qualified_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    qualified: &str,
    namespace: Option<&str>,
) -> Result<(Option<String>, String), JsError> {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";
    if qualified.chars().any(|c| c == '>' || c.is_whitespace()) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The qualified name provided is not a valid XML name.",
        ));
    }
    let (prefix, local) = match qualified.find(':') {
        Some(0) => {
            return Err(throw_dom_exception(
                vm,
                host,
                "InvalidCharacterError",
                "The qualified name provided has an empty prefix.",
            ));
        }
        Some(idx) => {
            let prefix = &qualified[..idx];
            let local = &qualified[idx + 1..];
            if prefix.is_empty() || local.is_empty() {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "InvalidCharacterError",
                    "The qualified name provided has an empty prefix or local name.",
                ));
            }
            (Some(prefix.to_owned()), local.to_owned())
        }
        None => (None, qualified.to_owned()),
    };
    if !local.chars().next().is_some_and(is_name_start_char) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The qualified name provided has an invalid name-start character.",
        ));
    }
    let prefix = prefix.as_deref();
    if prefix == Some("xml") && namespace != Some(XML_NS) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NamespaceError",
            "The prefix 'xml' can only be bound to the XML namespace.",
        ));
    }
    if prefix == Some("xmlns") && namespace != Some(XMLNS_NS) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NamespaceError",
            "The prefix 'xmlns' can only be bound to the XMLNS namespace.",
        ));
    }
    if namespace == Some(XMLNS_NS) && prefix != Some("xmlns") && qualified != "xmlns" {
        return Err(throw_dom_exception(
            vm,
            host,
            "NamespaceError",
            "The XMLNS namespace can only be used with the xmlns prefix.",
        ));
    }
    if qualified == "xmlns" && namespace != Some(XMLNS_NS) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NamespaceError",
            "The 'xmlns' name requires the XMLNS namespace.",
        ));
    }
    if namespace.is_none() && prefix.is_some() {
        return Err(throw_dom_exception(
            vm,
            host,
            "NamespaceError",
            "A namespace prefix requires a namespace.",
        ));
    }
    Ok((prefix.map(str::to_owned), local))
}

fn validate_doctype_qualified_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    qualified: &str,
) -> Result<(), JsError> {
    if qualified.chars().any(|c| c == '>' || c.is_whitespace()) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The qualified name provided is not a valid XML name.",
        ));
    }
    Ok(())
}

fn set_owner_document_recursive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    doc_val: Value,
) {
    let val = wrap_node(vm, node);
    set_internal(vm, host, val, "__ks_owner_document", doc_val);
    for child in node_children(vm, node) {
        set_owner_document_recursive(vm, host, child, doc_val);
    }
}

fn implementation_has_feature(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::TRUE)
}

fn implementation_create_html_document(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let has_title = !args.is_empty() && !arg(args, 0).is_undefined();
    let title = if has_title {
        arg_str(vm, host, args, 0)
    } else {
        String::new()
    };
    let doc_node = with_state_mut(|s| {
        let doc = &mut s.page.doc;
        let doc_node = doc.create_node(NodeKind::Document);
        let doctype = doc.create_document_type("html", "", "");
        let html_el = doc.create_element(LocalName::from("html"), NamespaceId::Html, None);
        let head_el = doc.create_element(LocalName::from("head"), NamespaceId::Html, None);
        let body_el = doc.create_element(LocalName::from("body"), NamespaceId::Html, None);
        if has_title {
            let title_el = doc.create_element(LocalName::from("title"), NamespaceId::Html, None);
            let text = doc.create_text(&title);
            doc.append_child(title_el, text);
            doc.append_child(head_el, title_el);
        }
        doc.append_child(html_el, head_el);
        doc.append_child(html_el, body_el);
        doc.append_child(doc_node, doctype);
        doc.append_child(doc_node, html_el);
        doc_node
    });
    let doc_val = wrap_node(vm, doc_node);
    set_internal(vm, host, doc_val, "__ks_detached_document", Value::TRUE);
    let ct = str_value(vm, "text/html");
    set_internal(vm, host, doc_val, "__ks_content_type", ct);
    for child in node_children(vm, doc_node) {
        set_owner_document_recursive(vm, host, child, doc_val);
    }
    Ok(doc_val)
}

fn implementation_create_document_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 3 {
        return Err(type_error("createDocumentType requires 3 arguments"));
    }
    let qualified = arg_str(vm, host, args, 0);
    let public_id = arg_str(vm, host, args, 1);
    let system_id = arg_str(vm, host, args, 2);
    validate_doctype_qualified_name(vm, host, &qualified)?;
    let node = with_state_mut(|s| {
        s.page
            .doc
            .create_document_type(&qualified, &public_id, &system_id)
    });
    let val = wrap_node(vm, node);
    if let Some(doc) = get_internal(vm, host, this, "__ks_impl_doc") {
        set_internal(vm, host, val, "__ks_owner_document", doc);
    }
    Ok(val)
}

fn implementation_create_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error("createDocument requires at least 2 arguments"));
    }
    let namespace_raw = opt_str(vm, host, args, 0);
    let namespace = namespace_raw.as_deref().filter(|s| !s.is_empty());
    let qn_val = arg(args, 1);
    let qualified = if qn_val.is_null() {
        String::new()
    } else {
        str_of(vm, host, qn_val)
    };
    let doctype_arg = arg(args, 2);
    let doctype_node = if doctype_arg.is_nullish() {
        None
    } else {
        match WaveWindState::unwrap_node(vm, doctype_arg) {
            Some(n) if node_kind(vm, n) == Some(NodeKind::DocumentType) => Some((n, doctype_arg)),
            _ => {
                return Err(type_error(
                    "The doctype argument must be a DocumentType or null.",
                ));
            }
        }
    };
    let (prefix, local) = if qualified.is_empty() {
        (None, String::new())
    } else {
        validate_qualified_name(vm, host, &qualified, namespace)?
    };
    let doc_node = with_state_mut(|s| s.page.doc.create_node(NodeKind::Document));
    let doc_val = wrap_node(vm, doc_node);
    if let Some(proto) = global_proto(vm, host, "XMLDocument") {
        set_object_proto(vm, host, doc_val, Value::from_object(proto));
    }
    set_internal(vm, host, doc_val, "__ks_detached_document", Value::TRUE);
    set_internal(vm, host, doc_val, "__ks_xml_document", Value::TRUE);
    let content_type = match namespace {
        Some("http://www.w3.org/1999/xhtml") => "application/xhtml+xml",
        Some("http://www.w3.org/2000/svg") => "image/svg+xml",
        _ => "application/xml",
    };
    let ct = str_value(vm, content_type);
    set_internal(vm, host, doc_val, "__ks_content_type", ct);
    if let Some((dt_node, dt_val)) = doctype_node {
        if let Some(old_parent) = parent_of(vm, dt_node) {
            with_state_mut(|s| {
                s.page.remove_child(old_parent, dt_node);
            });
        }
        let ok = with_state_mut(|s| s.page.doc.append_child(doc_node, dt_node));
        if !ok {
            return Err(JsError::new(
                ErrorKind::Error,
                "createDocument failed to append doctype",
            ));
        }
        set_internal(vm, host, dt_val, "__ks_owner_document", doc_val);
    }
    if !qualified.is_empty() {
        let ns_id = match namespace {
            Some("http://www.w3.org/1999/xhtml") => NamespaceId::Html,
            Some("http://www.w3.org/2000/svg") => NamespaceId::Svg,
            Some("http://www.w3.org/1998/Math/MathML") => NamespaceId::MathMl,
            Some("http://www.w3.org/1999/xlink") => NamespaceId::XLink,
            Some("http://www.w3.org/XML/1998/namespace") => NamespaceId::Xml,
            Some("http://www.w3.org/2000/xmlns/") => NamespaceId::Xmlns,
            Some(_) => NamespaceId::Custom,
            None => NamespaceId::None,
        };
        let local_name = if ns_id == NamespaceId::Html {
            LocalName::from(local.to_ascii_lowercase())
        } else {
            LocalName::from(local.as_str())
        };
        let prefix_atom = prefix.as_deref().map(markup5ever::Prefix::from);
        let el = with_state_mut(|s| {
            let el = s.page.doc.create_element(local_name, ns_id, prefix_atom);
            if ns_id == NamespaceId::Custom
                && let Some(uri) = namespace
            {
                s.page
                    .doc
                    .set_element_custom_namespace(el, markup5ever::Namespace::from(uri));
            }
            s.page.doc.append_child(doc_node, el);
            el
        });
        let el_val = wrap_node(vm, el);
        set_internal(vm, host, el_val, "__ks_owner_document", doc_val);
    }
    Ok(doc_val)
}

fn doc_implementation(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if let Some(cached) = get_internal(vm, host, this, "__ks_implementation")
        && cached.is_object()
    {
        return Ok(cached);
    }
    let proto = global_proto(vm, host, "DOMImplementation");
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let obj = Value::from_object(id);
    set_internal(vm, host, obj, "__ks_impl_doc", this);
    set_internal(vm, host, this, "__ks_implementation", obj);
    Ok(obj)
}

fn fonts_check(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::TRUE)
}
fn fonts_load(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let arr = make_js_array(vm, host, &[], None);
    Ok(resolved_promise(vm, host, arr))
}
fn doc_fonts(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if let Some(cached) = get_internal(vm, host, this, "__ks_fonts")
        && cached.is_object()
    {
        return Ok(cached);
    }
    let ready = resolved_promise(vm, host, Value::UNDEFINED);
    let status = str_value(vm, "loaded");
    let obj = make_plain_object(
        vm,
        host,
        &[("status", status), ("ready", ready)],
    );
    if let Some(id) = obj.as_object() {
        install_method(vm, host, id, "check", fonts_check);
        install_method(vm, host, id, "load", fonts_load);
        install_method(vm, host, id, "addEventListener", noop_method);
        install_method(vm, host, id, "removeEventListener", noop_method);
    }
    set_internal(vm, host, this, "__ks_fonts", obj);
    Ok(obj)
}
fn doc_timeline(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if let Some(cached) = get_internal(vm, host, this, "__ks_timeline")
        && cached.is_object()
    {
        return Ok(cached);
    }
    let now = with_state(|s| s.timers.now_ms);
    let obj = make_plain_object(
        vm,
        host,
        &[
            ("currentTime", Value::from_number(now)),
            ("duration", Value::from_number(0.0)),
        ],
    );
    set_internal(vm, host, this, "__ks_timeline", obj);
    Ok(obj)
}
fn doc_adopted_style_sheets_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if let Some(v) = get_internal(vm, host, this, "__ks_adopted_sheets") {
        return Ok(v);
    }
    Ok(make_js_array(vm, host, &[], None))
}
fn doc_adopted_style_sheets_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    set_internal(vm, host, this, "__ks_adopted_sheets", arg(args, 0));
    Ok(Value::UNDEFINED)
}

fn doc_create_element(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let raw = arg_str(vm, host, args, 0);
    let is_xml = get_internal(vm, host, this, "__ks_xml_document").is_some();
    let detached = get_internal(vm, host, this, "__ks_detached_document").is_some();
    let node = with_state_mut(|s| {
        if is_xml {
            let node = s.page.doc.create_element(
                LocalName::from(raw.as_str()),
                NamespaceId::None,
                None,
            );
            node
        } else {
            let tag = raw.to_ascii_lowercase();
            let local = LocalName::from(tag.as_str());
            let node = s.page.create_element(local);
            if tag == "template" {
                let frag = s.page.create_document_fragment();
                s.page.doc.set_template_contents(node, Some(frag));
            }
            node
        }
    });
    let val = wrap_node(vm, node);
    if is_xml {
        let proto = with_state(|s| s.protos.element);
        set_reflector_proto(vm, val, proto);
    }
    if detached {
        set_internal(vm, host, val, "__ks_owner_document", this);
    }
    Ok(val)
}

fn doc_create_element_ns(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let ns_uri = opt_str(vm, host, args, 0);
    let qualified = arg_str(vm, host, args, 1);
    let detached = get_internal(vm, host, this, "__ks_detached_document").is_some();
    let custom_ns = match ns_uri.as_deref() {
        Some(uri)
            if !uri.is_empty()
                && uri != "http://www.w3.org/1999/xhtml"
                && uri != "http://www.w3.org/2000/svg"
                && uri != "http://www.w3.org/1998/Math/MathML" =>
        {
            Some(uri.to_owned())
        }
        _ => None,
    };
    let node = with_state_mut(|s| {
        let node = s.page.create_element_ns(ns_uri.as_deref(), &qualified);
        if let Some(uri) = &custom_ns {
            s.page
                .doc
                .set_element_custom_namespace(node, markup5ever::Namespace::from(uri.as_str()));
        }
        if qualified.eq_ignore_ascii_case("template") {
            let frag = s.page.create_document_fragment();
            s.page.doc.set_template_contents(node, Some(frag));
        }
        node
    });
    let val = wrap_node(vm, node);
    let proto = match ns_uri.as_deref() {
        Some("http://www.w3.org/1999/xhtml") => None,
        Some("http://www.w3.org/2000/svg") => with_state(|s| s.protos.svg_element),
        Some("http://www.w3.org/1998/Math/MathML") => {
            let mathml = hidden_proto(vm, "__ks_mathml_element_proto");
            mathml.or_else(|| with_state(|s| s.protos.element))
        }
        _ => with_state(|s| s.protos.element),
    };
    set_reflector_proto(vm, val, proto);
    if detached {
        set_internal(vm, host, val, "__ks_owner_document", this);
    }
    Ok(val)
}

fn doc_create_text_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = arg_str(vm, host, args, 0);
    let detached = get_internal(vm, host, this, "__ks_detached_document").is_some();
    let node = with_state_mut(|s| s.page.create_text_node(&text));
    let val = wrap_node(vm, node);
    if detached {
        set_internal(vm, host, val, "__ks_owner_document", this);
    }
    Ok(val)
}
fn doc_create_comment(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = arg_str(vm, host, args, 0);
    let detached = get_internal(vm, host, this, "__ks_detached_document").is_some();
    let node = with_state_mut(|s| s.page.create_comment(&text));
    let val = wrap_node(vm, node);
    if detached {
        set_internal(vm, host, val, "__ks_owner_document", this);
    }
    Ok(val)
}

fn is_xml_name_start(c: char) -> bool {
    let cp = c as u32;
    c == ':' || c == '_' || c.is_ascii_alphabetic()
        || matches!(cp,
            0xC0..=0xD6 | 0xD8..=0xF6 | 0xF8..=0x2FF | 0x370..=0x37D | 0x37F..=0x1FFF
            | 0x200C..=0x200D | 0x2070..=0x218F | 0x2C00..=0x2FEF | 0x3001..=0xD7FF
            | 0xF900..=0xFDCF | 0xFDF0..=0xFFFD | 0x10000..=0xEFFFF)
}

fn is_xml_name_char(c: char) -> bool {
    let cp = c as u32;
    is_xml_name_start(c)
        || c == '-' || c == '.' || c.is_ascii_digit()
        || matches!(cp, 0xB7 | 0x0300..=0x036F | 0x203F..=0x2040)
}

fn is_valid_xml_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    is_xml_name_start(first) && chars.all(is_xml_name_char)
}

fn doc_create_processing_instruction(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error("createProcessingInstruction requires 2 arguments"));
    }
    let target = arg_str(vm, host, args, 0);
    let data = arg_str(vm, host, args, 1);
    if !is_valid_xml_name(&target) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The target provided is not a valid XML name.",
        ));
    }
    if data.contains("?>") {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The data provided contains '?>'.",
        ));
    }
    let node = with_state_mut(|s| {
        s.page.doc.create_processing_instruction(&target, &data)
    });
    let val = wrap_node(vm, node);
    set_internal(vm, host, val, "__ks_owner_document", this);
    Ok(val)
}

fn pi_target(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let target = with_state(|s| {
        s.page
            .doc
            .pi_info(node)
            .map(|info| info.target.clone())
            .unwrap_or_default()
    });
    Ok(str_value(vm, &target))
}
fn doc_create_document_fragment(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_document_fragment());
    Ok(wrap_node(vm, node))
}
fn doc_get_element_by_id(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    let main_root = with_state(|s| s.page.document_root());
    let found = if root == main_root {
        with_state(|s| s.page.doc.get_element_by_id(&id))
    } else {
        with_state_mut(|s| s.page.query_selector(root, &format!("#{id}")).ok().flatten())
    };
    Ok(wrap_opt(vm, found))
}
fn doc_query_selector(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let selector = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    let found = with_state_mut(|s| s.page.query_selector(root, &selector)).map_err(selector_error)?;
    Ok(wrap_opt(vm, found))
}
fn doc_query_selector_all(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let selector = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    let found = with_state_mut(|s| s.page.query_selector_all(root, &selector)).map_err(selector_error)?;
    Ok(node_list_value(vm, host, found, false))
}
fn doc_get_elements_by_tag_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let tag = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    let found = with_state(|s| s.page.get_elements_by_tag_name(root, &tag));
    Ok(node_list_value(vm, host, found, true))
}
fn doc_get_elements_by_class_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let names = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    let found = with_state(|s| s.page.get_elements_by_class_name(root, &names));
    Ok(node_list_value(vm, host, found, true))
}
fn doc_get_elements_by_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let name = arg_str(vm, host, args, 0);
    let key = format!("__ks_byname_{name}");
    let kind = format!("byname:{name}");
    doc_live_collection(vm, host, this, &key, &kind, false, false)
}
fn doc_has_focus(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::TRUE)
}
fn doc_create_event(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let interface = arg_str(vm, host, args, 0);
    let kind = if interface.is_empty() {
        "Event".to_owned()
    } else {
        interface
    };
    Ok(crate::web_apis::create_event_obj(vm, host, &kind, "", false, false))
}
fn doc_import_node(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Err(type_error("importNode requires a Node"));
    };
    let deep = arg_bool(vm, args, 1);
    let cloned = with_state_mut(|s| s.page.clone_node(node, deep));
    Ok(wrap_node(vm, cloned))
}
fn doc_adopt_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = arg(args, 0);
    let Some(node) = WaveWindState::unwrap_node(vm, value) else {
        return Err(type_error("adoptNode requires a Node"));
    };
    if node_kind(vm, node) == Some(NodeKind::Document) && !is_fragment(vm, node) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "Documents cannot be adopted.",
        ));
    }
    if let Some(parent) = parent_of(vm, node) {
        dom_remove_child(vm, host, parent, node)?;
    }
    set_owner_document_recursive(vm, host, node, this);
    Ok(value)
}
fn doc_element_from_point(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = arg_f64(vm, host, args, 0) as f32;
    let y = arg_f64(vm, host, args, 1) as f32;
    let found = with_state_mut(|s| s.page.element_from_point(x, y));
    Ok(wrap_opt(vm, found))
}
fn doc_elements_from_point(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = arg_f64(vm, host, args, 0) as f32;
    let y = arg_f64(vm, host, args, 1) as f32;
    let nodes = with_state_mut(|s| {
        s.page.ensure_layout();
        let mut out = Vec::new();
        for hit in s.page.layout.hit_test_stack(PhysicalPoint { x, y }) {
            if let Some(node) = hit.node_id {
                if !out.contains(&node) {
                    out.push(node);
                }
            }
        }
        out
    });
    let items: Vec<Value> = nodes.into_iter().map(|n| wrap_node(vm, n)).collect();
    Ok(make_js_array(vm, host, &items, None))
}
fn doc_exec_command(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::FALSE)
}
fn current_doc_value(vm: &mut Vm) -> Value {
    let root = with_state(|s| s.page.document_root());
    wrap_node(vm, root)
}

fn doc_is_main(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> bool {
    if get_internal(vm, host, this, "__ks_detached_document").is_some() {
        return false;
    }
    let main_root = with_state(|s| s.page.document_root());
    match WaveWindState::unwrap_node(vm, this) {
        Some(node) => node == main_root || node_kind(vm, node) == Some(NodeKind::Document),
        None => true,
    }
}

fn doc_open(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        return Ok(Value::UNDEFINED);
    }
    let url = with_state(|s| s.url.to_string());
    with_state_mut(|s| {
        s.page.load_html("", &url);
        s.page.text = wave_text::TextContext::new();
        s.page.paint = wave_paint::DisplayListBuilder::new();
        s.ready_state = "loading";
    });
    bump_dom_epoch();
    let doc_val = current_doc_value(vm);
    let empty_buf = str_value(vm, "");
    set_internal(vm, host, doc_val, "__ks_open_write", Value::TRUE);
    set_internal(vm, host, doc_val, "__ks_open_write_buf", empty_buf);
    set_internal(vm, host, doc_val, "__ks_open_write_flushed", Value::FALSE);
    Ok(Value::UNDEFINED)
}

fn doc_write_impl(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], newline: bool) -> Result<Value, JsError> {
    let mut html = String::new();
    for &value in args {
        html.push_str(&str_of(vm, host, value));
    }
    if newline {
        html.push('\n');
    }
    if html.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let doc_val = current_doc_value(vm);
    let open_write = get_internal(vm, host, doc_val, "__ks_open_write")
        .is_some_and(|v| bool_of(vm, v));
    let lower = html.to_ascii_lowercase();
    let full_doc = lower.contains("<html") || lower.contains("<!doctype");
    if doc_is_main(vm, host, this) && (open_write || full_doc) {
        let prev = if open_write {
            get_internal(vm, host, doc_val, "__ks_open_write_buf")
                .filter(|v| v.is_string())
                .map(|v| with_js_str(vm, v, |s| s.to_owned()))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let mut buf = prev;
        buf.push_str(&html);
        let url = with_state(|s| s.url.to_string());
        with_state_mut(|s| {
            s.page.load_html(&buf, &url);
            s.page.text = wave_text::TextContext::new();
            s.page.paint = wave_paint::DisplayListBuilder::new();
            s.ready_state = "loading";
        });
        bump_dom_epoch();
        let new_doc_val = current_doc_value(vm);
        let buf_val = str_value(vm, &buf);
        set_internal(vm, host, new_doc_val, "__ks_open_write", Value::TRUE);
        set_internal(vm, host, new_doc_val, "__ks_open_write_buf", buf_val);
        set_internal(vm, host, new_doc_val, "__ks_open_write_flushed", Value::TRUE);
        return Ok(Value::UNDEFINED);
    }
    let target = with_state(|s| {
        s.page
            .body_element()
            .or_else(|| s.page.document_element())
            .unwrap_or_else(|| s.page.document_root())
    });
    let nodes = parse_html_fragment_nodes(vm, target, &html);
    let nodes = unwrap_body_document_nodes(vm, nodes);
    for node in nodes {
        dom_insert_before(vm, host, target, node, None)?;
    }
    Ok(Value::UNDEFINED)
}
fn doc_write(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    doc_write_impl(vm, host, this, args, false)
}
fn doc_writeln(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    doc_write_impl(vm, host, this, args, true)
}
fn doc_close(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        return Ok(Value::UNDEFINED);
    }
    let doc_val = current_doc_value(vm);
    let open_write = get_internal(vm, host, doc_val, "__ks_open_write")
        .is_some_and(|v| bool_of(vm, v));
    if open_write {
        let buf = get_internal(vm, host, doc_val, "__ks_open_write_buf")
            .filter(|v| v.is_string())
            .map(|v| with_js_str(vm, v, |s| s.to_owned()))
            .unwrap_or_default();
        let flushed = get_internal(vm, host, doc_val, "__ks_open_write_flushed")
            .is_some_and(|v| bool_of(vm, v));
        if !buf.is_empty() && !flushed {
            let url = with_state(|s| s.url.to_string());
            with_state_mut(|s| {
                s.page.load_html(&buf, &url);
                s.page.text = wave_text::TextContext::new();
                s.page.paint = wave_paint::DisplayListBuilder::new();
            });
            bump_dom_epoch();
        }
        let doc_val = current_doc_value(vm);
        let empty_buf = str_value(vm, "");
        set_internal(vm, host, doc_val, "__ks_open_write", Value::FALSE);
        set_internal(vm, host, doc_val, "__ks_open_write_buf", empty_buf);
        set_internal(vm, host, doc_val, "__ks_open_write_flushed", Value::FALSE);
    }
    with_state_mut(|s| s.ready_state = "complete");
    sync_named_properties(vm, host);
    Ok(Value::UNDEFINED)
}
fn doc_create_range(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(crate::web_apis::create_range(vm, host))
}
fn doc_get_selection(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(crate::web_apis::get_selection(vm, host))
}
fn doc_create_tree_walker(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let Some(root) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Err(type_error("createTreeWalker requires a root Node"));
    };
    let what_to_show = if args.get(1).is_some_and(|v| !v.is_undefined()) {
        arg_u32(vm, host, args, 1)
    } else {
        0xFFFF_FFFF
    };
    let filter = arg(args, 2);
    Ok(crate::web_apis::create_tree_walker(vm, host, root, what_to_show, filter))
}
fn doc_create_node_iterator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    doc_create_tree_walker(vm, host, Value::UNDEFINED, args)
}
fn doc_create_attribute(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let name = arg_str(vm, host, args, 0);
    if name.is_empty() {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The name provided is empty.",
        ));
    }
    let is_xml = get_internal(vm, host, this, "__ks_xml_document").is_some();
    let local = if is_xml { name.clone() } else { name.to_ascii_lowercase() };
    let name_v = str_value(vm, &local);
    let local_v = str_value(vm, &local);
    let empty = str_value(vm, "");
    let attr_proto = global_proto(vm, host, "Attr");
    Ok(make_plain_object_with_proto(
        vm,
        host,
        attr_proto,
        &[
            ("name", name_v),
            ("localName", local_v),
            ("namespaceURI", Value::NULL),
            ("prefix", Value::NULL),
            ("value", empty),
            ("specified", Value::TRUE),
            ("ownerElement", Value::NULL),
            ("ownerDocument", this),
            ("nodeType", Value::from_i32(2)),
            ("nodeName", name_v),
        ],
    ))
}

fn attr_value_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    match get_prop(vm, host, this, "value") {
        Ok(v) if !v.is_undefined() => Ok(v),
        _ => Ok(str_value(vm, "")),
    }
}

fn attr_value_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = str_of(vm, host, arg(args, 0));
    let value = str_value(vm, &text);
    set_prop(vm, host, this, "value", value)?;
    Ok(Value::UNDEFINED)
}

fn doc_create_cdata_section(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let is_html = get_internal(vm, host, this, "__ks_xml_document").is_none();
    if is_html {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "CDATA sections are not supported in HTML documents.",
        ));
    }
    let data = arg_str(vm, host, args, 0);
    if data.contains("]]>") {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The data provided contains ']]>'.",
        ));
    }
    let detached = get_internal(vm, host, this, "__ks_detached_document").is_some();
    let node = with_state_mut(|s| s.page.create_text_node(&data));
    let val = wrap_node(vm, node);
    stamp_cdata(vm, host, val);
    if detached {
        set_internal(vm, host, val, "__ks_owner_document", this);
    }
    Ok(val)
}

fn stamp_cdata(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, val: Value) {
    let proto = hidden_proto(vm, "__ks_cdata_proto");
    set_reflector_proto(vm, val, proto);
    set_internal(vm, host, val, "__ks_cdata", Value::TRUE);
}
fn doc_exit_fullscreen(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    set_internal(vm, host, this, "__ks_fullscreen_element", Value::NULL);
    Ok(resolved_promise(vm, host, Value::UNDEFINED))
}
fn doc_get_animations(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(make_js_array(vm, host, &[], None))
}

fn document_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let doc_node = with_state_mut(|s| s.page.doc.create_node(NodeKind::Document));
    let doc_val = wrap_node(vm, doc_node);
    let doc_proto = global_proto(vm, host, "Document");
    set_reflector_proto(vm, doc_val, doc_proto);
    set_internal(vm, host, doc_val, "__ks_detached_document", Value::TRUE);
    set_internal(vm, host, doc_val, "__ks_xml_document", Value::TRUE);
    let ct = str_value(vm, "application/xml");
    set_internal(vm, host, doc_val, "__ks_content_type", ct);
    Ok(doc_val)
}

// ---------------------------------------------------------------------------
// DocumentFragment / ShadowRoot
// ---------------------------------------------------------------------------

fn fragment_children(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let children = element_children_of(vm, node);
    Ok(node_list_value(vm, host, children, true))
}
fn fragment_child_element_count(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let count = element_children_of(vm, node).len();
    Ok(Value::from_u32(count as u32))
}
fn fragment_first_element_child(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let child = with_state(|s| s.page.first_element_child(node));
    Ok(wrap_opt(vm, child))
}
fn fragment_last_element_child(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let child = with_state(|s| s.page.last_element_child(node));
    Ok(wrap_opt(vm, child))
}
fn fragment_query_selector(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found = with_state_mut(|s| s.page.query_selector(node, &selector)).map_err(selector_error)?;
    Ok(wrap_opt(vm, found))
}
fn fragment_query_selector_all(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found = with_state_mut(|s| s.page.query_selector_all(node, &selector)).map_err(selector_error)?;
    Ok(node_list_value(vm, host, found, false))
}
fn fragment_get_element_by_id(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let id = arg_str(vm, host, args, 0);
    let all = with_state(|s| s.page.get_elements_by_tag_name(node, "*"));
    for candidate in all {
        if attr_string(vm, candidate, "id").as_deref() == Some(id.as_str()) {
            return Ok(wrap_node(vm, candidate));
        }
    }
    Ok(Value::NULL)
}
fn fragment_get_elements_by_tag_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let tag = arg_str(vm, host, args, 0);
    let found = with_state(|s| s.page.get_elements_by_tag_name(node, &tag));
    Ok(node_list_value(vm, host, found, true))
}
fn fragment_get_elements_by_class_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let names = arg_str(vm, host, args, 0);
    let found = with_state(|s| s.page.get_elements_by_class_name(node, &names));
    Ok(node_list_value(vm, host, found, true))
}
fn fragment_append(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    for child in nodes {
        dom_insert_before(vm, host, node, child, None)?;
    }
    Ok(Value::UNDEFINED)
}
fn fragment_prepend(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    let reference = first_child_of(vm, node);
    for child in nodes {
        dom_insert_before(vm, host, node, child, reference)?;
    }
    Ok(Value::UNDEFINED)
}
fn fragment_replace_children(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    remove_all_children(vm, host, node);
    let nodes = args_to_nodes(vm, host, args)?;
    for child in nodes {
        dom_insert_before(vm, host, node, child, None)?;
    }
    Ok(Value::UNDEFINED)
}

fn ctor_illegal(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

fn fragment_ctor(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_document_fragment());
    Ok(wrap_node(vm, node))
}

fn install_ctor_shared(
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

fn child_proto(vm: &mut Vm, parent: ObjectId) -> ObjectId {
    make_proto(vm, Some(parent))
}

/// Builds and registers the full DOM prototype chain and constructors in Wind.
pub fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    // ---- Prototype chain ----
    let event_target = make_proto(vm, None);
    let node = child_proto(vm, event_target);
    let character_data = child_proto(vm, node);
    let text = child_proto(vm, character_data);
    let cdata_section = child_proto(vm, text);
    declare_hidden_proto(vm, "__ks_cdata_proto", cdata_section);
    let comment = child_proto(vm, character_data);
    let processing_instruction = child_proto(vm, character_data);
    declare_hidden_proto(vm, "__ks_pi_proto", processing_instruction);
    let document_type = child_proto(vm, node);
    let document = child_proto(vm, node);
    let html_document = child_proto(vm, document);
    let xml_document = child_proto(vm, document);
    let document_fragment = child_proto(vm, node);
    let shadow_root = child_proto(vm, document_fragment);
    let dom_implementation = make_proto(vm, None);
    let named_node_map = make_proto(vm, None);
    let attr_proto = child_proto(vm, node);
    let element = child_proto(vm, node);
    let html_element = child_proto(vm, element);
    let svg_element = child_proto(vm, element);
    let mathml_element = child_proto(vm, element);
    declare_hidden_proto(vm, "__ks_mathml_element_proto", mathml_element);

    let html_input = child_proto(vm, html_element);
    let html_textarea = child_proto(vm, html_element);
    let html_select = child_proto(vm, html_element);
    let html_option = child_proto(vm, html_element);
    let html_button = child_proto(vm, html_element);
    let html_form = child_proto(vm, html_element);
    let html_anchor = child_proto(vm, html_element);
    let html_area = child_proto(vm, html_element);
    let html_base = child_proto(vm, html_element);
    let html_link = child_proto(vm, html_element);
    let html_output = child_proto(vm, html_element);
    let html_script = child_proto(vm, html_element);
    let html_style = child_proto(vm, html_element);
    let html_image = child_proto(vm, html_element);
    let html_object = child_proto(vm, html_element);
    let html_embed = child_proto(vm, html_element);
    let html_iframe = child_proto(vm, html_element);
    let html_template = child_proto(vm, html_element);
    let html_label = child_proto(vm, html_element);
    let html_meta = child_proto(vm, html_element);
    let html_canvas = child_proto(vm, html_element);
    let html_media = child_proto(vm, html_element);
    let video_proto = child_proto(vm, html_media);
    let audio_proto = child_proto(vm, html_media);
    let html_dialog = child_proto(vm, html_element);
    let html_details = child_proto(vm, html_element);
    let html_div = child_proto(vm, html_element);
    let html_span = child_proto(vm, html_element);
    let html_unknown = child_proto(vm, html_element);

    // Alias HTML element prototypes.
    let p_proto = child_proto(vm, html_element);
    let heading_proto = child_proto(vm, html_element);
    let ul_proto = child_proto(vm, html_element);
    let ol_proto = child_proto(vm, html_element);
    let li_proto = child_proto(vm, html_element);
    let table_proto = child_proto(vm, html_element);
    let table_section_proto = child_proto(vm, html_element);
    let table_row_proto = child_proto(vm, html_element);
    let table_cell_proto = child_proto(vm, html_element);
    let body_proto = child_proto(vm, html_element);
    let head_proto = child_proto(vm, html_element);
    let html_proto = child_proto(vm, html_element);
    let title_proto = child_proto(vm, html_element);

    let array_proto = vm.intrinsics.array_proto;
    let node_list = make_proto(vm, array_proto);
    let html_collection = make_proto(vm, array_proto);
    let dom_rect = make_proto(vm, None);

    with_state_mut(|s| {
        let p = &mut s.protos;
        p.event_target = Some(event_target);
        p.node = Some(node);
        p.character_data = Some(character_data);
        p.text = Some(text);
        p.comment = Some(comment);
        p.document_type = Some(document_type);
        p.document = Some(html_document);
        p.document_fragment = Some(document_fragment);
        p.shadow_root = Some(shadow_root);
        p.element = Some(element);
        p.html_element = Some(html_element);
        p.svg_element = Some(svg_element);
        p.html_input = Some(html_input);
        p.html_textarea = Some(html_textarea);
        p.html_select = Some(html_select);
        p.html_option = Some(html_option);
        p.html_button = Some(html_button);
        p.html_form = Some(html_form);
        p.html_anchor = Some(html_anchor);
        p.html_link = Some(html_link);
        p.html_script = Some(html_script);
        p.html_style = Some(html_style);
        p.html_image = Some(html_image);
        p.html_iframe = Some(html_iframe);
        p.html_template = Some(html_template);
        p.html_label = Some(html_label);
        p.html_meta = Some(html_meta);
        p.html_canvas = Some(html_canvas);
        p.html_media = Some(html_media);
        p.html_dialog = Some(html_dialog);
        p.html_details = Some(html_details);
        p.html_div = Some(html_div);
        p.html_span = Some(html_span);
        p.html_unknown = Some(html_unknown);
        p.node_list = Some(node_list);
        p.html_collection = Some(html_collection);
        p.dom_rect = Some(dom_rect);

        let tag_map: &[(&str, ObjectId)] = &[
            ("input", html_input),
            ("textarea", html_textarea),
            ("select", html_select),
            ("option", html_option),
            ("button", html_button),
            ("form", html_form),
            ("a", html_anchor),
            ("area", html_area),
            ("base", html_base),
            ("link", html_link),
            ("output", html_output),
            ("script", html_script),
            ("style", html_style),
            ("img", html_image),
            ("object", html_object),
            ("embed", html_embed),
            ("iframe", html_iframe),
            ("template", html_template),
            ("label", html_label),
            ("meta", html_meta),
            ("canvas", html_canvas),
            ("video", video_proto),
            ("audio", audio_proto),
            ("dialog", html_dialog),
            ("details", html_details),
            ("div", html_div),
            ("span", html_span),
            ("p", p_proto),
            ("h1", heading_proto),
            ("h2", heading_proto),
            ("h3", heading_proto),
            ("h4", heading_proto),
            ("h5", heading_proto),
            ("h6", heading_proto),
            ("ul", ul_proto),
            ("ol", ol_proto),
            ("li", li_proto),
            ("table", table_proto),
            ("thead", table_section_proto),
            ("tbody", table_section_proto),
            ("tfoot", table_section_proto),
            ("tr", table_row_proto),
            ("th", table_cell_proto),
            ("td", table_cell_proto),
            ("body", body_proto),
            ("head", head_proto),
            ("html", html_proto),
            ("title", title_proto),
        ];
        for &(tag, proto) in tag_map {
            p.tag_protos.insert(tag.to_owned(), proto);
        }
    });

    // ---- EventTarget ----
    install_method(vm, host, event_target, "addEventListener", et_add_event_listener);
    install_method(vm, host, event_target, "removeEventListener", et_remove_event_listener);
    install_method(vm, host, event_target, "dispatchEvent", et_dispatch_event);
    install_ctor(vm, host, "EventTarget", event_target, et_ctor);

    // ---- Node ----
    let node_ctor = install_ctor(vm, host, "Node", node, ctor_illegal);
    let node_constants: &[(&str, i32)] = &[
        ("ELEMENT_NODE", 1),
        ("ATTRIBUTE_NODE", 2),
        ("TEXT_NODE", 3),
        ("CDATA_SECTION_NODE", 4),
        ("PROCESSING_INSTRUCTION_NODE", 7),
        ("COMMENT_NODE", 8),
        ("DOCUMENT_NODE", 9),
        ("DOCUMENT_TYPE_NODE", 10),
        ("DOCUMENT_FRAGMENT_NODE", 11),
        ("DOCUMENT_POSITION_DISCONNECTED", 1),
        ("DOCUMENT_POSITION_PRECEDING", 2),
        ("DOCUMENT_POSITION_FOLLOWING", 4),
        ("DOCUMENT_POSITION_CONTAINS", 8),
        ("DOCUMENT_POSITION_CONTAINED_BY", 16),
        ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32),
    ];
    for &(name, value) in node_constants {
        let val = Value::from_i32(value);
        install_data(vm, host, node_ctor, name, val, false, true, false);
        install_data(vm, host, node, name, val, false, true, false);
    }
    install_accessor(vm, host, node, "nodeType", Some(node_type), None);
    install_accessor(vm, host, node, "nodeName", Some(node_name), None);
    install_accessor(vm, host, node, "ownerDocument", Some(node_owner_document), None);
    install_accessor(vm, host, node, "parentNode", Some(node_parent_node), None);
    install_accessor(vm, host, node, "parentElement", Some(node_parent_element), None);
    install_accessor(vm, host, node, "firstChild", Some(node_first_child), None);
    install_accessor(vm, host, node, "lastChild", Some(node_last_child), None);
    install_accessor(vm, host, node, "nextSibling", Some(node_next_sibling), None);
    install_accessor(vm, host, node, "previousSibling", Some(node_previous_sibling), None);
    install_accessor(vm, host, node, "childNodes", Some(node_child_nodes), None);
    install_accessor(vm, host, node, "isConnected", Some(node_is_connected), None);
    install_accessor(vm, host, node, "baseURI", Some(node_base_uri), None);
    install_accessor(vm, host, node, "textContent", Some(node_text_content), Some(node_text_content_set));
    install_accessor(vm, host, node, "nodeValue", Some(node_node_value), Some(node_node_value_set));
    install_method(vm, host, node, "appendChild", node_append_child);
    install_method(vm, host, node, "insertBefore", node_insert_before);
    install_method(vm, host, node, "removeChild", node_remove_child);
    install_method(vm, host, node, "replaceChild", node_replace_child);
    install_method(vm, host, node, "hasChildNodes", node_has_child_nodes);
    install_method(vm, host, node, "contains", node_contains);
    install_method(vm, host, node, "getRootNode", node_get_root_node);
    install_method(vm, host, node, "isSameNode", node_is_same_node);
    install_method(vm, host, node, "isEqualNode", node_is_equal_node);
    install_method(vm, host, node, "normalize", node_normalize);
    install_method(vm, host, node, "compareDocumentPosition", node_compare_document_position);
    install_method(vm, host, node, "cloneNode", node_clone_node);

    // ---- CharacterData / Text / Comment / DocumentType ----
    install_ctor(vm, host, "CharacterData", character_data, ctor_illegal);
    install_accessor(vm, host, character_data, "data", Some(char_data_get), Some(char_data_set));
    install_accessor(vm, host, character_data, "length", Some(char_data_length), None);
    install_accessor(vm, host, character_data, "wholeText", Some(char_data_whole_text), None);
    install_method(vm, host, character_data, "substringData", char_data_substring_data);
    install_method(vm, host, character_data, "appendData", char_data_append_data);
    install_method(vm, host, character_data, "insertData", char_data_insert_data);
    install_method(vm, host, character_data, "deleteData", char_data_delete_data);
    install_method(vm, host, character_data, "replaceData", char_data_replace_data);
    install_method(vm, host, character_data, "splitText", char_data_split_text);
    install_method(vm, host, character_data, "remove", char_data_remove);
    install_method(vm, host, character_data, "before", char_data_before);
    install_method(vm, host, character_data, "after", char_data_after);
    install_method(vm, host, character_data, "replaceWith", char_data_replace_with);
    install_accessor(vm, host, character_data, "nextElementSibling", Some(char_data_next_element_sibling), None);
    install_accessor(vm, host, character_data, "previousElementSibling", Some(char_data_prev_element_sibling), None);

    install_ctor(vm, host, "Text", text, text_ctor);
    install_ctor(vm, host, "CDATASection", cdata_section, ctor_illegal);
    install_ctor(vm, host, "Comment", comment, comment_ctor);
    install_ctor(vm, host, "ProcessingInstruction", processing_instruction, ctor_illegal);
    install_accessor(vm, host, processing_instruction, "target", Some(pi_target), None);
    install_ctor(vm, host, "DocumentType", document_type, ctor_illegal);
    install_accessor(vm, host, document_type, "name", Some(doctype_name), None);
    install_accessor(vm, host, document_type, "publicId", Some(doctype_public_id), None);
    install_accessor(vm, host, document_type, "systemId", Some(doctype_system_id), None);
    install_method(vm, host, document_type, "remove", char_data_remove);
    install_method(vm, host, document_type, "before", char_data_before);
    install_method(vm, host, document_type, "after", char_data_after);
    install_method(vm, host, document_type, "replaceWith", char_data_replace_with);

    // ---- DOMImplementation / NamedNodeMap / Attr ----
    install_method(vm, host, dom_implementation, "hasFeature", implementation_has_feature);
    install_method(vm, host, dom_implementation, "createHTMLDocument", implementation_create_html_document);
    install_method(vm, host, dom_implementation, "createDocumentType", implementation_create_document_type);
    install_method(vm, host, dom_implementation, "createDocument", implementation_create_document);
    install_ctor(vm, host, "DOMImplementation", dom_implementation, ctor_illegal);
    install_ctor(vm, host, "NamedNodeMap", named_node_map, ctor_illegal);
    install_ctor(vm, host, "Attr", attr_proto, ctor_illegal);
    install_accessor(vm, host, attr_proto, "nodeValue", Some(attr_value_get), Some(attr_value_set));
    install_accessor(vm, host, attr_proto, "textContent", Some(attr_value_get), Some(attr_value_set));

    // ---- NodeList / HTMLCollection / DOMRect ----
    for proto in [node_list, html_collection] {
        install_method(vm, host, proto, "item", list_item);
        install_method(vm, host, proto, "namedItem", list_named_item);
        install_accessor(vm, host, proto, "length", Some(collection_length_get), None);
    }
    for (name, func) in [
        ("item", list_item as NativeFnPtr),
        ("namedItem", list_named_item as NativeFnPtr),
    ] {
        let atom = vm.intern(name);
        let f = vm.register_native(atom, func);
        install_data(vm, host, html_collection, name, f, true, true, true);
    }
    install_ctor(vm, host, "NodeList", node_list, ctor_illegal);
    install_ctor(vm, host, "HTMLCollection", html_collection, ctor_illegal);
    for proto in [node_list, html_collection] {
        let proto_val = Value::from_object(proto);
        for idx in 0..COLLECTION_PROTO_INDEX_COUNT {
            define_collection_index_accessor(vm, host, proto_val, idx, false);
        }
    }

    install_accessor(vm, host, dom_rect, "x", Some(dom_rect_x), None);
    install_accessor(vm, host, dom_rect, "y", Some(dom_rect_y), None);
    install_accessor(vm, host, dom_rect, "width", Some(dom_rect_width), None);
    install_accessor(vm, host, dom_rect, "height", Some(dom_rect_height), None);
    install_accessor(vm, host, dom_rect, "top", Some(dom_rect_top), None);
    install_accessor(vm, host, dom_rect, "right", Some(dom_rect_right), None);
    install_accessor(vm, host, dom_rect, "bottom", Some(dom_rect_bottom), None);
    install_accessor(vm, host, dom_rect, "left", Some(dom_rect_left), None);
    install_method(vm, host, dom_rect, "toJSON", dom_rect_to_json);
    install_ctor(vm, host, "DOMRect", dom_rect, dom_rect_ctor);

    // ---- Element ----
    install_ctor(vm, host, "Element", element, ctor_illegal);
    install_accessor(vm, host, element, "tagName", Some(element_tag_name), None);
    install_accessor(vm, host, element, "localName", Some(element_local_name), None);
    install_accessor(vm, host, element, "namespaceURI", Some(element_namespace_uri), None);
    install_accessor(vm, host, element, "prefix", Some(element_prefix), None);
    install_accessor(vm, host, element, "attributes", Some(element_attributes), None);
    install_accessor(vm, host, element, "innerHTML", Some(element_inner_html), Some(element_inner_html_set));
    install_accessor(vm, host, element, "outerHTML", Some(element_outer_html), None);
    install_accessor(vm, host, element, "classList", Some(element_class_list), None);
    install_accessor(vm, host, element, "children", Some(element_children), None);
    install_accessor(vm, host, element, "childElementCount", Some(element_child_element_count), None);
    install_accessor(vm, host, element, "firstElementChild", Some(element_first_element_child), None);
    install_accessor(vm, host, element, "lastElementChild", Some(element_last_element_child), None);
    install_accessor(vm, host, element, "nextElementSibling", Some(element_next_element_sibling), None);
    install_accessor(vm, host, element, "previousElementSibling", Some(element_prev_element_sibling), None);
    install_accessor(vm, host, element, "id", Some(element_id_get), Some(element_id_set));
    install_accessor(vm, host, element, "className", Some(element_class_name_get), Some(element_class_name_set));
    install_accessor(vm, host, element, "slot", Some(element_slot_get), Some(element_slot_set));
    install_aria_reflections(vm, host, element);
    install_accessor(vm, host, element, "clientWidth", Some(element_client_width), None);
    install_accessor(vm, host, element, "clientHeight", Some(element_client_height), None);
    install_accessor(vm, host, element, "clientTop", Some(element_client_top), None);
    install_accessor(vm, host, element, "clientLeft", Some(element_client_left), None);
    install_accessor(vm, host, element, "scrollWidth", Some(element_scroll_width), None);
    install_accessor(vm, host, element, "scrollHeight", Some(element_scroll_height), None);
    install_accessor(vm, host, element, "scrollTop", Some(element_scroll_top_get), Some(element_scroll_top_set));
    install_accessor(vm, host, element, "scrollLeft", Some(element_scroll_left_get), Some(element_scroll_left_set));
    install_method(vm, host, element, "getAttribute", element_get_attribute);
    install_method(vm, host, element, "setAttribute", element_set_attribute);
    install_method(vm, host, element, "removeAttribute", element_remove_attribute);
    install_method(vm, host, element, "hasAttribute", element_has_attribute);
    install_method(vm, host, element, "toggleAttribute", element_toggle_attribute);
    install_method(vm, host, element, "getAttributeNames", element_get_attribute_names);
    install_method(vm, host, element, "hasAttributes", element_has_attributes);
    install_method(vm, host, element, "getAttributeNode", element_get_attribute_node);
    install_method(vm, host, element, "getAttributeNodeNS", element_get_attribute_node_ns);
    install_method(vm, host, element, "setAttributeNS", element_set_attribute_ns);
    install_method(vm, host, element, "getAttributeNS", element_get_attribute_ns);
    install_method(vm, host, element, "removeAttributeNS", element_remove_attribute_ns);
    install_method(vm, host, element, "hasAttributeNS", element_has_attribute_ns);
    install_method(vm, host, element, "matches", element_matches);
    install_method(vm, host, element, "closest", element_closest);
    install_method(vm, host, element, "querySelector", element_query_selector);
    install_method(vm, host, element, "querySelectorAll", element_query_selector_all);
    install_method(vm, host, element, "getElementsByTagName", element_get_elements_by_tag_name);
    install_method(vm, host, element, "getElementsByClassName", element_get_elements_by_class_name);
    install_method(vm, host, element, "append", element_append);
    install_method(vm, host, element, "prepend", element_prepend);
    install_method(vm, host, element, "before", element_before);
    install_method(vm, host, element, "after", element_after);
    install_method(vm, host, element, "replaceWith", element_replace_with);
    install_method(vm, host, element, "replaceChildren", element_replace_children);
    install_method(vm, host, element, "remove", element_remove);
    install_method(vm, host, element, "insertAdjacentHTML", element_insert_adjacent_html);
    install_method(vm, host, element, "insertAdjacentElement", element_insert_adjacent_element);
    install_method(vm, host, element, "insertAdjacentText", element_insert_adjacent_text);
    install_method(vm, host, element, "getBoundingClientRect", element_get_bounding_client_rect);
    install_method(vm, host, element, "getClientRects", element_get_client_rects);
    install_method(vm, host, element, "scroll", element_scroll);
    install_method(vm, host, element, "scrollTo", element_scroll_to);
    install_method(vm, host, element, "scrollBy", element_scroll_by);
    install_method(vm, host, element, "scrollIntoView", element_scroll_into_view);
    install_method(vm, host, element, "setPointerCapture", element_set_pointer_capture);
    install_method(vm, host, element, "releasePointerCapture", element_release_pointer_capture);
    install_method(vm, host, element, "hasPointerCapture", element_has_pointer_capture);
    install_method(vm, host, element, "requestFullscreen", element_request_fullscreen);
    install_method(vm, host, element, "checkVisibility", element_check_visibility);
    install_method(vm, host, element, "animate", element_animate);
    install_method(vm, host, element, "getAnimations", element_get_animations);
    install_method(vm, host, element, "attachShadow", element_attach_shadow);

    // ---- HTMLElement / SVGElement ----
    install_ctor(vm, host, "HTMLElement", html_element, ctor_illegal);
    install_accessor(vm, host, html_element, "style", Some(html_style_get), Some(html_style_set));
    install_accessor(vm, host, html_element, "dataset", Some(html_dataset_get), None);
    install_accessor(vm, host, html_element, "relList", Some(html_rel_list_get), None);
    install_accessor(vm, host, html_element, "title", Some(html_title_get), Some(html_title_set));
    install_accessor(vm, host, html_element, "lang", Some(html_lang_get), Some(html_lang_set));
    install_accessor(vm, host, html_element, "dir", Some(html_dir_get), Some(html_dir_set));
    install_accessor(vm, host, html_element, "hidden", Some(html_hidden_get), Some(html_hidden_set));
    install_accessor(vm, host, html_element, "tabIndex", Some(html_tab_index_get), Some(html_tab_index_set));
    install_accessor(vm, host, html_element, "contentEditable", Some(html_content_editable_get), Some(html_content_editable_set));
    install_accessor(vm, host, html_element, "isContentEditable", Some(html_is_content_editable), None);
    install_accessor(vm, host, html_element, "innerText", Some(html_inner_text_get), Some(html_inner_text_set));
    install_accessor(vm, host, html_element, "autofocus", Some(html_autofocus_get), Some(html_autofocus_set));
    install_accessor(vm, host, html_element, "inert", Some(html_inert_get), Some(html_inert_set));
    install_accessor(vm, host, html_element, "nonce", Some(html_nonce_get), Some(html_nonce_set));
    install_accessor(vm, host, html_element, "accessKey", Some(html_access_key_get), Some(html_access_key_set));
    install_accessor(vm, host, html_element, "accessKeyLabel", Some(html_access_key_label_get), None);
    install_accessor(vm, host, html_element, "offsetWidth", Some(html_offset_width), None);
    install_accessor(vm, host, html_element, "offsetHeight", Some(html_offset_height), None);
    install_accessor(vm, host, html_element, "offsetTop", Some(html_offset_top), None);
    install_accessor(vm, host, html_element, "offsetLeft", Some(html_offset_left), None);
    install_accessor(vm, host, html_element, "offsetParent", Some(html_offset_parent), None);
    install_method(vm, host, html_element, "focus", html_focus);
    install_method(vm, host, html_element, "blur", html_blur);
    install_method(vm, host, html_element, "click", html_click);
    install_event_handler_props(vm, host, html_element);

    install_ctor(vm, host, "MathMLElement", mathml_element, ctor_illegal);
    install_accessor(vm, host, mathml_element, "relList", Some(html_rel_list_get), None);
    install_ctor(vm, host, "SVGElement", svg_element, ctor_illegal);
    install_accessor(vm, host, svg_element, "style", Some(html_style_get), Some(html_style_set));
    install_accessor(vm, host, svg_element, "dataset", Some(html_dataset_get), None);
    install_accessor(vm, host, svg_element, "relList", Some(html_rel_list_get), None);
    install_accessor(vm, host, svg_element, "title", Some(html_title_get), Some(html_title_set));
    install_accessor(vm, host, svg_element, "lang", Some(html_lang_get), Some(html_lang_set));
    install_accessor(vm, host, svg_element, "dir", Some(html_dir_get), Some(html_dir_set));
    install_method(vm, host, svg_element, "focus", html_focus);
    install_method(vm, host, svg_element, "blur", html_blur);
    install_method(vm, host, svg_element, "createSVGRect", svg_create_svg_rect);
    install_event_handler_props(vm, host, svg_element);

    // ---- HTML element subclasses ----
    install_ctor(vm, host, "HTMLInputElement", html_input, ctor_illegal);
    install_accessor(vm, host, html_input, "value", Some(input_value_get), Some(input_value_set));
    install_accessor(vm, host, html_input, "defaultValue", Some(input_default_value_get), Some(input_default_value_set));
    install_accessor(vm, host, html_input, "checked", Some(input_checked_get), Some(input_checked_set));
    install_accessor(vm, host, html_input, "defaultChecked", Some(input_default_checked_get), Some(input_default_checked_set));
    install_accessor(vm, host, html_input, "type", Some(input_type_get), Some(input_type_set));
    install_accessor(vm, host, html_input, "name", Some(input_name_get), Some(input_name_set));
    install_accessor(vm, host, html_input, "disabled", Some(input_disabled_get), Some(input_disabled_set));
    install_accessor(vm, host, html_input, "required", Some(input_required_get), Some(input_required_set));
    install_accessor(vm, host, html_input, "readOnly", Some(input_read_only_get), Some(input_read_only_set));
    install_accessor(vm, host, html_input, "placeholder", Some(input_placeholder_get), Some(input_placeholder_set));
    install_accessor(vm, host, html_input, "autocomplete", Some(input_autocomplete_get), Some(input_autocomplete_set));
    install_accessor(vm, host, html_input, "min", Some(input_min_get), Some(input_min_set));
    install_accessor(vm, host, html_input, "max", Some(input_max_get), Some(input_max_set));
    install_accessor(vm, host, html_input, "step", Some(input_step_get), Some(input_step_set));
    install_accessor(vm, host, html_input, "pattern", Some(input_pattern_get), Some(input_pattern_set));
    install_accessor(vm, host, html_input, "accept", Some(input_accept_get), Some(input_accept_set));
    install_accessor(vm, host, html_input, "multiple", Some(input_multiple_get), Some(input_multiple_set));
    install_accessor(vm, host, html_input, "selectionStart", Some(selection_start_get), Some(selection_start_set));
    install_accessor(vm, host, html_input, "selectionEnd", Some(selection_end_get), Some(selection_end_set));
    install_accessor(vm, host, html_input, "form", Some(input_form_get), None);
    install_accessor(vm, host, html_input, "labels", Some(input_labels_get), None);
    install_method(vm, host, html_input, "setSelectionRange", input_set_selection_range);
    install_method(vm, host, html_input, "select", input_select);
    install_method(vm, host, html_input, "checkValidity", input_check_validity);
    install_method(vm, host, html_input, "setCustomValidity", input_set_custom_validity);

    install_ctor(vm, host, "HTMLTextAreaElement", html_textarea, ctor_illegal);
    install_accessor(vm, host, html_textarea, "value", Some(textarea_value_get), Some(textarea_value_set));
    install_accessor(vm, host, html_textarea, "defaultValue", Some(textarea_default_value_get), Some(textarea_default_value_set));
    install_accessor(vm, host, html_textarea, "name", Some(textarea_name_get), Some(textarea_name_set));
    install_accessor(vm, host, html_textarea, "disabled", Some(textarea_disabled_get), Some(textarea_disabled_set));
    install_accessor(vm, host, html_textarea, "required", Some(textarea_required_get), Some(textarea_required_set));
    install_accessor(vm, host, html_textarea, "readOnly", Some(textarea_read_only_get), Some(textarea_read_only_set));
    install_accessor(vm, host, html_textarea, "placeholder", Some(textarea_placeholder_get), Some(textarea_placeholder_set));
    install_accessor(vm, host, html_textarea, "rows", Some(textarea_rows_get), Some(textarea_rows_set));
    install_accessor(vm, host, html_textarea, "cols", Some(textarea_cols_get), Some(textarea_cols_set));
    install_accessor(vm, host, html_textarea, "selectionStart", Some(selection_start_get), Some(selection_start_set));
    install_accessor(vm, host, html_textarea, "selectionEnd", Some(selection_end_get), Some(selection_end_set));
    install_accessor(vm, host, html_textarea, "form", Some(input_form_get), None);
    install_method(vm, host, html_textarea, "setSelectionRange", input_set_selection_range);
    install_method(vm, host, html_textarea, "select", input_select);
    install_method(vm, host, html_textarea, "checkValidity", input_check_validity);
    install_method(vm, host, html_textarea, "setCustomValidity", input_set_custom_validity);

    install_ctor(vm, host, "HTMLSelectElement", html_select, ctor_illegal);
    install_accessor(vm, host, html_select, "value", Some(select_value_get), Some(select_value_set));
    install_accessor(vm, host, html_select, "name", Some(select_name_get), Some(select_name_set));
    install_accessor(vm, host, html_select, "disabled", Some(select_disabled_get), Some(select_disabled_set));
    install_accessor(vm, host, html_select, "required", Some(select_required_get), Some(select_required_set));
    install_accessor(vm, host, html_select, "multiple", Some(select_multiple_get), Some(select_multiple_set));
    install_accessor(vm, host, html_select, "options", Some(select_options_get), None);
    install_accessor(vm, host, html_select, "selectedIndex", Some(select_selected_index_get), Some(select_selected_index_set));
    install_accessor(vm, host, html_select, "selectedOptions", Some(select_selected_options_get), None);
    install_accessor(vm, host, html_select, "type", Some(select_type_get), None);
    install_accessor(vm, host, html_select, "form", Some(select_form_get), None);
    install_method(vm, host, html_select, "checkValidity", select_check_validity);

    install_ctor(vm, host, "HTMLOptionElement", html_option, option_ctor);
    install_ctor_shared(vm, host, "Option", html_option, option_ctor);
    install_accessor(vm, host, html_option, "value", Some(option_value_get), Some(option_value_set));
    install_accessor(vm, host, html_option, "text", Some(option_text_get), Some(option_text_set));
    install_accessor(vm, host, html_option, "disabled", Some(option_disabled_get), Some(option_disabled_set));
    install_accessor(vm, host, html_option, "selected", Some(option_selected_get), Some(option_selected_set));
    install_accessor(vm, host, html_option, "defaultSelected", Some(option_default_selected_get), Some(option_default_selected_set));
    install_accessor(vm, host, html_option, "index", Some(option_index_get), None);
    install_accessor(vm, host, html_option, "form", Some(option_form_get), None);

    install_ctor(vm, host, "HTMLButtonElement", html_button, ctor_illegal);
    install_accessor(vm, host, html_button, "type", Some(button_type_get), Some(button_type_set));
    install_accessor(vm, host, html_button, "value", Some(button_value_get), Some(button_value_set));
    install_accessor(vm, host, html_button, "name", Some(button_name_get), Some(button_name_set));
    install_accessor(vm, host, html_button, "disabled", Some(button_disabled_get), Some(button_disabled_set));
    install_accessor(vm, host, html_button, "form", Some(button_form_get), None);
    install_method(vm, host, html_button, "checkValidity", button_check_validity);

    install_ctor(vm, host, "HTMLFormElement", html_form, ctor_illegal);
    install_accessor(vm, host, html_form, "action", Some(form_action_get), Some(form_action_set));
    install_accessor(vm, host, html_form, "method", Some(form_method_get), Some(form_method_set));
    install_accessor(vm, host, html_form, "name", Some(form_name_get), Some(form_name_set));
    install_accessor(vm, host, html_form, "target", Some(form_target_get), Some(form_target_set));
    install_accessor(vm, host, html_form, "elements", Some(form_elements_get), None);
    install_method(vm, host, html_form, "submit", form_submit);
    install_method(vm, host, html_form, "requestSubmit", form_request_submit);
    install_method(vm, host, html_form, "reset", form_reset);
    install_method(vm, host, html_form, "checkValidity", form_check_validity);

    install_ctor(vm, host, "HTMLAnchorElement", html_anchor, ctor_illegal);
    install_accessor(vm, host, html_anchor, "href", Some(anchor_href_get), Some(anchor_href_set));
    install_accessor(vm, host, html_anchor, "target", Some(anchor_target_get), Some(anchor_target_set));
    install_accessor(vm, host, html_anchor, "rel", Some(anchor_rel_get), Some(anchor_rel_set));
    install_accessor(vm, host, html_anchor, "download", Some(anchor_download_get), Some(anchor_download_set));
    install_accessor(vm, host, html_anchor, "type", Some(anchor_type_get), Some(anchor_type_set));
    install_accessor(vm, host, html_anchor, "protocol", Some(anchor_protocol_get), Some(anchor_protocol_set));
    install_accessor(vm, host, html_anchor, "username", Some(anchor_username_get), Some(anchor_username_set));
    install_accessor(vm, host, html_anchor, "password", Some(anchor_password_get), Some(anchor_password_set));
    install_accessor(vm, host, html_anchor, "host", Some(anchor_host_get), Some(anchor_host_set));
    install_accessor(vm, host, html_anchor, "hostname", Some(anchor_hostname_get), Some(anchor_hostname_set));
    install_accessor(vm, host, html_anchor, "port", Some(anchor_port_get), Some(anchor_port_set));
    install_accessor(vm, host, html_anchor, "pathname", Some(anchor_pathname_get), Some(anchor_pathname_set));
    install_accessor(vm, host, html_anchor, "search", Some(anchor_search_get), Some(anchor_search_set));
    install_accessor(vm, host, html_anchor, "hash", Some(anchor_hash_get), Some(anchor_hash_set));
    install_accessor(vm, host, html_anchor, "origin", Some(anchor_origin_get), None);
    install_method(vm, host, html_anchor, "toString", anchor_to_string);

    install_ctor(vm, host, "HTMLAreaElement", html_area, ctor_illegal);
    install_accessor(vm, host, html_area, "href", Some(anchor_href_get), Some(anchor_href_set));
    install_accessor(vm, host, html_area, "target", Some(anchor_target_get), Some(anchor_target_set));
    install_accessor(vm, host, html_area, "rel", Some(anchor_rel_get), Some(anchor_rel_set));
    install_accessor(vm, host, html_area, "download", Some(anchor_download_get), Some(anchor_download_set));
    install_accessor(vm, host, html_area, "type", Some(anchor_type_get), Some(anchor_type_set));
    install_accessor(vm, host, html_area, "protocol", Some(anchor_protocol_get), Some(anchor_protocol_set));
    install_accessor(vm, host, html_area, "username", Some(anchor_username_get), Some(anchor_username_set));
    install_accessor(vm, host, html_area, "password", Some(anchor_password_get), Some(anchor_password_set));
    install_accessor(vm, host, html_area, "host", Some(anchor_host_get), Some(anchor_host_set));
    install_accessor(vm, host, html_area, "hostname", Some(anchor_hostname_get), Some(anchor_hostname_set));
    install_accessor(vm, host, html_area, "port", Some(anchor_port_get), Some(anchor_port_set));
    install_accessor(vm, host, html_area, "pathname", Some(anchor_pathname_get), Some(anchor_pathname_set));
    install_accessor(vm, host, html_area, "search", Some(anchor_search_get), Some(anchor_search_set));
    install_accessor(vm, host, html_area, "hash", Some(anchor_hash_get), Some(anchor_hash_set));
    install_accessor(vm, host, html_area, "origin", Some(anchor_origin_get), None);
    install_method(vm, host, html_area, "toString", anchor_to_string);

    install_ctor(vm, host, "HTMLBaseElement", html_base, ctor_illegal);
    install_accessor(vm, host, html_base, "href", Some(base_href_get), Some(base_href_set));
    install_accessor(vm, host, html_base, "target", Some(base_target_get), Some(base_target_set));

    install_ctor(vm, host, "HTMLLinkElement", html_link, ctor_illegal);
    install_accessor(vm, host, html_link, "href", Some(link_href_get), Some(link_href_set));
    install_accessor(vm, host, html_link, "rel", Some(link_rel_get), Some(link_rel_set));
    install_accessor(vm, host, html_link, "as", Some(link_as_get), Some(link_as_set));
    install_accessor(vm, host, html_link, "media", Some(link_media_get), Some(link_media_set));
    install_accessor(vm, host, html_link, "type", Some(link_type_get), Some(link_type_set));
    install_accessor(vm, host, html_link, "crossOrigin", Some(link_cross_origin_get), Some(link_cross_origin_set));
    install_accessor(vm, host, html_link, "integrity", Some(link_integrity_get), Some(link_integrity_set));
    install_accessor(vm, host, html_link, "disabled", Some(link_disabled_get), Some(link_disabled_set));
    install_accessor(vm, host, html_link, "sizes", Some(link_sizes_get), Some(link_sizes_set));
    install_accessor(vm, host, html_link, "sheet", Some(link_sheet_get), None);

    install_ctor(vm, host, "HTMLOutputElement", html_output, ctor_illegal);
    install_accessor(vm, host, html_output, "htmlFor", Some(output_html_for_get), Some(output_html_for_set));

    let html_script_ctor = install_ctor(vm, host, "HTMLScriptElement", html_script, ctor_illegal);
    install_method(vm, host, html_script_ctor, "supports", script_supports);
    install_accessor(vm, host, html_script, "src", Some(script_src_get), Some(script_src_set));
    install_accessor(vm, host, html_script, "type", Some(script_type_get), Some(script_type_set));
    install_accessor(vm, host, html_script, "async", Some(script_async_get), Some(script_async_set));
    install_accessor(vm, host, html_script, "defer", Some(script_defer_get), Some(script_defer_set));
    install_accessor(vm, host, html_script, "noModule", Some(script_no_module_get), Some(script_no_module_set));
    install_accessor(vm, host, html_script, "crossOrigin", Some(script_cross_origin_get), Some(script_cross_origin_set));
    install_accessor(vm, host, html_script, "integrity", Some(script_integrity_get), Some(script_integrity_set));
    install_accessor(vm, host, html_script, "charset", Some(script_charset_get), Some(script_charset_set));
    install_accessor(vm, host, html_script, "text", Some(script_text_get), Some(script_text_set));

    install_ctor(vm, host, "HTMLStyleElement", html_style, ctor_illegal);
    install_accessor(vm, host, html_style, "media", Some(style_media_get), Some(style_media_set));
    install_accessor(vm, host, html_style, "type", Some(style_type_get), Some(style_type_set));
    install_accessor(vm, host, html_style, "disabled", Some(style_disabled_get), Some(style_disabled_set));
    install_accessor(vm, host, html_style, "sheet", Some(style_sheet_get), None);

    install_ctor(vm, host, "HTMLImageElement", html_image, image_ctor);
    install_accessor(vm, host, html_image, "name", Some(image_name_get), Some(image_name_set));
    install_accessor(vm, host, html_image, "src", Some(image_src_get), Some(image_src_set));
    install_accessor(vm, host, html_image, "alt", Some(image_alt_get), Some(image_alt_set));
    install_accessor(vm, host, html_image, "srcset", Some(image_srcset_get), Some(image_srcset_set));
    install_accessor(vm, host, html_image, "sizes", Some(image_sizes_get), Some(image_sizes_set));
    install_accessor(vm, host, html_image, "loading", Some(image_loading_get), Some(image_loading_set));
    install_accessor(vm, host, html_image, "decoding", Some(image_decoding_get), Some(image_decoding_set));
    install_accessor(vm, host, html_image, "width", Some(image_width_get), Some(image_width_set));
    install_accessor(vm, host, html_image, "height", Some(image_height_get), Some(image_height_set));
    install_accessor(vm, host, html_image, "complete", Some(image_complete_get), None);
    install_accessor(vm, host, html_image, "naturalWidth", Some(image_natural_width_get), None);
    install_accessor(vm, host, html_image, "naturalHeight", Some(image_natural_height_get), None);
    install_accessor(vm, host, html_image, "currentSrc", Some(image_current_src_get), None);
    install_method(vm, host, html_image, "decode", image_decode);
    install_ctor_shared(vm, host, "Image", html_image, image_ctor);

    install_ctor(vm, host, "HTMLObjectElement", html_object, ctor_illegal);
    install_accessor(vm, host, html_object, "name", Some(object_name_get), Some(object_name_set));
    install_ctor(vm, host, "HTMLEmbedElement", html_embed, ctor_illegal);
    install_accessor(vm, host, html_embed, "name", Some(embed_name_get), Some(embed_name_set));

    install_ctor(vm, host, "HTMLIFrameElement", html_iframe, ctor_illegal);
    install_accessor(vm, host, html_iframe, "src", Some(iframe_src_get), Some(iframe_src_set));
    install_accessor(vm, host, html_iframe, "name", Some(iframe_name_get), Some(iframe_name_set));
    install_accessor(vm, host, html_iframe, "allow", Some(iframe_allow_get), Some(iframe_allow_set));
    install_accessor(vm, host, html_iframe, "width", Some(iframe_width_get), Some(iframe_width_set));
    install_accessor(vm, host, html_iframe, "height", Some(iframe_height_get), Some(iframe_height_set));
    install_accessor(vm, host, html_iframe, "sandbox", Some(iframe_sandbox_get), Some(iframe_sandbox_set));
    install_accessor(vm, host, html_iframe, "contentWindow", Some(iframe_content_window), None);
    install_accessor(vm, host, html_iframe, "contentDocument", Some(iframe_content_document), None);

    // Lightweight per-iframe window and location objects (for contentWindow).
    let iframe_window_proto = make_proto(vm, None);
    let iframe_location_proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_iframe_window_proto", iframe_window_proto);
    declare_hidden_proto(vm, "__ks_iframe_location_proto", iframe_location_proto);
    install_accessor(vm, host, iframe_location_proto, "href", Some(iframe_location_href_get), Some(iframe_location_href_set));
    install_method(vm, host, iframe_location_proto, "assign", iframe_location_assign);
    install_method(vm, host, iframe_location_proto, "replace", iframe_location_assign);
    install_method(vm, host, iframe_location_proto, "reload", iframe_location_reload);
    install_method(vm, host, iframe_location_proto, "toString", iframe_location_to_string);
    install_accessor(vm, host, iframe_window_proto, "document", Some(iframe_window_document_get), None);
    install_accessor(vm, host, iframe_window_proto, "DOMException", Some(iframe_window_dom_exception_get), None);
    install_accessor(vm, host, iframe_window_proto, "location", Some(iframe_window_location_get), Some(iframe_window_location_set));
    for (name, get) in [
        ("Object", iframe_win_object as NativeFnPtr),
        ("TypeError", iframe_win_type_error),
        ("Proxy", iframe_win_proxy),
        ("EventTarget", iframe_win_event_target),
        ("Event", iframe_win_event),
        ("Node", iframe_win_node),
        ("Element", iframe_win_element),
        ("Document", iframe_win_document_ctor),
        ("NodeFilter", iframe_win_node_filter),
        ("window", iframe_win_window),
        ("self", iframe_win_window),
        ("globalThis", iframe_win_window),
        ("addEventListener", iframe_win_add_event_listener),
        ("removeEventListener", iframe_win_remove_event_listener),
        ("dispatchEvent", iframe_win_dispatch_event),
        ("postMessage", iframe_win_post_message),
        ("reportError", iframe_win_report_error),
        ("setTimeout", iframe_win_set_timeout),
        ("clearTimeout", iframe_win_clear_timeout),
    ] {
        install_accessor(vm, host, iframe_window_proto, name, Some(get), None);
    }

    install_ctor(vm, host, "HTMLTemplateElement", html_template, ctor_illegal);
    install_accessor(vm, host, html_template, "content", Some(template_content_get), None);

    install_ctor(vm, host, "HTMLLabelElement", html_label, ctor_illegal);
    install_accessor(vm, host, html_label, "htmlFor", Some(label_html_for_get), Some(label_html_for_set));
    install_accessor(vm, host, html_label, "control", Some(label_control_get), None);

    install_ctor(vm, host, "HTMLMetaElement", html_meta, ctor_illegal);
    install_accessor(vm, host, html_meta, "name", Some(meta_name_get), Some(meta_name_set));
    install_accessor(vm, host, html_meta, "content", Some(meta_content_get), Some(meta_content_set));
    install_accessor(vm, host, html_meta, "httpEquiv", Some(meta_http_equiv_get), Some(meta_http_equiv_set));

    install_ctor(vm, host, "HTMLCanvasElement", html_canvas, ctor_illegal);
    install_accessor(vm, host, html_canvas, "width", Some(canvas_width_get), Some(canvas_width_set));
    install_accessor(vm, host, html_canvas, "height", Some(canvas_height_get), Some(canvas_height_set));
    install_method(vm, host, html_canvas, "getContext", canvas_get_context);

    install_ctor(vm, host, "HTMLMediaElement", html_media, ctor_illegal);
    install_accessor(vm, host, html_media, "src", Some(media_src_get), Some(media_src_set));
    install_accessor(vm, host, html_media, "paused", Some(media_paused_get), None);
    install_accessor(vm, host, html_media, "muted", Some(media_muted_get), Some(media_muted_set));
    install_accessor(vm, host, html_media, "currentTime", Some(media_current_time_get), Some(media_current_time_set));
    install_accessor(vm, host, html_media, "duration", Some(media_duration_get), None);
    install_accessor(vm, host, html_media, "volume", Some(media_volume_get), Some(media_volume_set));
    install_accessor(vm, host, html_media, "readyState", Some(media_ready_state_get), None);
    install_method(vm, host, html_media, "play", media_play);
    install_method(vm, host, html_media, "pause", media_pause);
    install_method(vm, host, html_media, "load", media_load);
    install_method(vm, host, html_media, "canPlayType", media_can_play_type);
    install_ctor(vm, host, "HTMLVideoElement", video_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLAudioElement", audio_proto, audio_ctor);
    install_ctor_shared(vm, host, "Audio", audio_proto, audio_ctor);

    install_ctor(vm, host, "HTMLDialogElement", html_dialog, ctor_illegal);
    install_accessor(vm, host, html_dialog, "open", Some(dialog_open_get), Some(dialog_open_set));
    install_method(vm, host, html_dialog, "show", dialog_show);
    install_method(vm, host, html_dialog, "showModal", dialog_show_modal);
    install_method(vm, host, html_dialog, "close", dialog_close);

    install_ctor(vm, host, "HTMLDetailsElement", html_details, ctor_illegal);
    install_accessor(vm, host, html_details, "open", Some(details_open_get), Some(details_open_set));

    install_ctor(vm, host, "HTMLDivElement", html_div, ctor_illegal);
    install_ctor(vm, host, "HTMLSpanElement", html_span, ctor_illegal);
    install_ctor(vm, host, "HTMLUnknownElement", html_unknown, ctor_illegal);

    // Alias constructors.
    install_ctor(vm, host, "HTMLParagraphElement", p_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLHeadingElement", heading_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLUListElement", ul_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLOListElement", ol_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLLIElement", li_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLTableElement", table_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLTableSectionElement", table_section_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLTableRowElement", table_row_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLTableCellElement", table_cell_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLBodyElement", body_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLHeadElement", head_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLHtmlElement", html_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLTitleElement", title_proto, ctor_illegal);

    // ---- Document ----
    install_ctor(vm, host, "Document", document, document_ctor);
    install_ctor(vm, host, "HTMLDocument", html_document, ctor_illegal);
    install_ctor(vm, host, "XMLDocument", xml_document, ctor_illegal);
    install_accessor(vm, host, document, "documentElement", Some(doc_document_element), None);
    install_accessor(vm, host, document, "head", Some(doc_head), None);
    install_accessor(vm, host, document, "body", Some(doc_body), None);
    install_accessor(vm, host, document, "doctype", Some(doc_doctype), None);
    install_accessor(vm, host, document, "title", Some(doc_title_get), Some(doc_title_set));
    install_accessor(vm, host, document, "URL", Some(doc_url_get), None);
    install_accessor(vm, host, document, "documentURI", Some(doc_url_get), None);
    install_accessor(vm, host, document, "baseURI", Some(doc_base_uri), None);
    install_accessor(vm, host, document, "domain", Some(doc_domain_get), None);
    install_accessor(vm, host, document, "referrer", Some(doc_referrer_get), None);
    install_accessor(vm, host, document, "cookie", Some(doc_cookie_get), Some(doc_cookie_set));
    install_accessor(vm, host, document, "readyState", Some(doc_ready_state), None);
    install_accessor(vm, host, document, "currentScript", Some(doc_current_script), None);
    install_accessor(vm, host, document, "defaultView", Some(doc_default_view), None);
    install_accessor(vm, host, document, "location", Some(doc_location), None);
    install_accessor(vm, host, document, "activeElement", Some(doc_active_element), None);
    install_accessor(vm, host, document, "scrollingElement", Some(doc_scrolling_element), None);
    install_accessor(vm, host, document, "styleSheets", Some(doc_style_sheets), None);
    install_accessor(vm, host, document, "scripts", Some(doc_scripts), None);
    install_accessor(vm, host, document, "images", Some(doc_images), None);
    install_accessor(vm, host, document, "links", Some(doc_links), None);
    install_accessor(vm, host, document, "forms", Some(doc_forms), None);
    install_accessor(vm, host, document, "embeds", Some(doc_embeds), None);
    install_accessor(vm, host, document, "plugins", Some(doc_embeds), None);
    install_accessor(vm, host, document, "characterSet", Some(doc_character_set), None);
    install_accessor(vm, host, document, "charset", Some(doc_character_set), None);
    install_accessor(vm, host, document, "inputEncoding", Some(doc_character_set), None);
    install_accessor(vm, host, document, "contentType", Some(doc_content_type), None);
    install_accessor(vm, host, document, "compatMode", Some(doc_compat_mode), None);
    install_accessor(vm, host, document, "dir", Some(doc_dir_get), Some(doc_dir_set));
    install_accessor(vm, host, document, "designMode", Some(doc_design_mode), None);
    install_accessor(vm, host, document, "hidden", Some(doc_false), None);
    install_accessor(vm, host, document, "visibilityState", Some(doc_visible_state), None);
    install_accessor(vm, host, document, "fullscreenElement", Some(doc_fullscreen_element), None);
    install_accessor(vm, host, document, "fullscreenEnabled", Some(doc_true), None);
    install_accessor(vm, host, document, "pointerLockElement", Some(doc_pointer_lock_element), None);
    install_accessor(vm, host, document, "implementation", Some(doc_implementation), None);
    install_accessor(vm, host, document, "fonts", Some(doc_fonts), None);
    install_accessor(vm, host, document, "timeline", Some(doc_timeline), None);
    install_accessor(vm, host, document, "adoptedStyleSheets", Some(doc_adopted_style_sheets_get), Some(doc_adopted_style_sheets_set));
    install_method(vm, host, document, "createElement", doc_create_element);
    install_method(vm, host, document, "createElementNS", doc_create_element_ns);
    install_method(vm, host, document, "createTextNode", doc_create_text_node);
    install_method(vm, host, document, "createComment", doc_create_comment);
    install_method(vm, host, document, "createProcessingInstruction", doc_create_processing_instruction);
    install_method(vm, host, document, "createDocumentFragment", doc_create_document_fragment);
    install_method(vm, host, document, "getElementById", doc_get_element_by_id);
    install_method(vm, host, document, "querySelector", doc_query_selector);
    install_method(vm, host, document, "querySelectorAll", doc_query_selector_all);
    install_method(vm, host, document, "getElementsByTagName", doc_get_elements_by_tag_name);
    install_method(vm, host, document, "getElementsByClassName", doc_get_elements_by_class_name);
    install_method(vm, host, document, "getElementsByName", doc_get_elements_by_name);
    install_method(vm, host, document, "hasFocus", doc_has_focus);
    install_method(vm, host, document, "createEvent", doc_create_event);
    install_method(vm, host, document, "importNode", doc_import_node);
    install_method(vm, host, document, "adoptNode", doc_adopt_node);
    install_method(vm, host, document, "elementFromPoint", doc_element_from_point);
    install_method(vm, host, document, "elementsFromPoint", doc_elements_from_point);
    install_method(vm, host, document, "execCommand", doc_exec_command);
    install_method(vm, host, document, "queryCommandSupported", doc_exec_command);
    install_method(vm, host, document, "write", doc_write);
    install_method(vm, host, document, "writeln", doc_writeln);
    install_method(vm, host, document, "open", doc_open);
    install_method(vm, host, document, "close", doc_close);
    install_method(vm, host, document, "createRange", doc_create_range);
    install_method(vm, host, document, "getSelection", doc_get_selection);
    install_method(vm, host, document, "createTreeWalker", doc_create_tree_walker);
    install_method(vm, host, document, "createNodeIterator", doc_create_node_iterator);
    install_method(vm, host, document, "createAttribute", doc_create_attribute);
    install_method(vm, host, document, "createCDATASection", doc_create_cdata_section);
    install_method(vm, host, document, "getAnimations", doc_get_animations);
    install_method(vm, host, document, "exitFullscreen", doc_exit_fullscreen);
    install_event_handler_props(vm, host, document);

    // ---- DocumentFragment / ShadowRoot ----
    install_ctor(vm, host, "DocumentFragment", document_fragment, fragment_ctor);
    for proto in [document_fragment, shadow_root] {
        install_accessor(vm, host, proto, "children", Some(fragment_children), None);
        install_accessor(vm, host, proto, "childElementCount", Some(fragment_child_element_count), None);
        install_accessor(vm, host, proto, "firstElementChild", Some(fragment_first_element_child), None);
        install_accessor(vm, host, proto, "lastElementChild", Some(fragment_last_element_child), None);
        install_method(vm, host, proto, "querySelector", fragment_query_selector);
        install_method(vm, host, proto, "querySelectorAll", fragment_query_selector_all);
        install_method(vm, host, proto, "getElementById", fragment_get_element_by_id);
        install_method(vm, host, proto, "getElementsByTagName", fragment_get_elements_by_tag_name);
        install_method(vm, host, proto, "getElementsByClassName", fragment_get_elements_by_class_name);
        install_method(vm, host, proto, "append", fragment_append);
        install_method(vm, host, proto, "prepend", fragment_prepend);
        install_method(vm, host, proto, "replaceChildren", fragment_replace_children);
    }
    install_ctor_shared(vm, host, "ShadowRoot", shadow_root, ctor_illegal);

    // ---- SVG alias constructors ----
    install_ctor(vm, host, "SVGSVGElement", svg_element, ctor_illegal);
    install_ctor_shared(vm, host, "SVGGraphicsElement", svg_element, ctor_illegal);
    install_ctor_shared(vm, host, "SVGPathElement", svg_element, ctor_illegal);
    install_ctor_shared(vm, host, "SVGGElement", svg_element, ctor_illegal);
    install_ctor_shared(vm, host, "SVGCircleElement", svg_element, ctor_illegal);
    install_ctor_shared(vm, host, "SVGRectElement", svg_element, ctor_illegal);

    // ---- Symbol.toStringTag on interface prototypes ----
    let tags: &[(ObjectId, &str)] = &[
        (event_target, "EventTarget"),
        (node, "Node"),
        (character_data, "CharacterData"),
        (text, "Text"),
        (cdata_section, "CDATASection"),
        (comment, "Comment"),
        (processing_instruction, "ProcessingInstruction"),
        (document_type, "DocumentType"),
        (document, "Document"),
        (html_document, "HTMLDocument"),
        (xml_document, "XMLDocument"),
        (document_fragment, "DocumentFragment"),
        (shadow_root, "ShadowRoot"),
        (element, "Element"),
        (html_element, "HTMLElement"),
        (svg_element, "SVGElement"),
        (mathml_element, "MathMLElement"),
        (html_input, "HTMLInputElement"),
        (html_textarea, "HTMLTextAreaElement"),
        (html_select, "HTMLSelectElement"),
        (html_option, "HTMLOptionElement"),
        (html_button, "HTMLButtonElement"),
        (html_form, "HTMLFormElement"),
        (html_anchor, "HTMLAnchorElement"),
        (html_link, "HTMLLinkElement"),
        (html_output, "HTMLOutputElement"),
        (html_script, "HTMLScriptElement"),
        (html_style, "HTMLStyleElement"),
        (html_image, "HTMLImageElement"),
        (html_object, "HTMLObjectElement"),
        (html_embed, "HTMLEmbedElement"),
        (html_iframe, "HTMLIFrameElement"),
        (html_template, "HTMLTemplateElement"),
        (html_label, "HTMLLabelElement"),
        (html_meta, "HTMLMetaElement"),
        (html_canvas, "HTMLCanvasElement"),
        (html_media, "HTMLMediaElement"),
        (video_proto, "HTMLVideoElement"),
        (audio_proto, "HTMLAudioElement"),
        (html_dialog, "HTMLDialogElement"),
        (html_details, "HTMLDetailsElement"),
        (html_div, "HTMLDivElement"),
        (html_span, "HTMLSpanElement"),
        (html_unknown, "HTMLUnknownElement"),
        (p_proto, "HTMLParagraphElement"),
        (heading_proto, "HTMLHeadingElement"),
        (ul_proto, "HTMLUListElement"),
        (ol_proto, "HTMLOListElement"),
        (li_proto, "HTMLLIElement"),
        (table_proto, "HTMLTableElement"),
        (table_section_proto, "HTMLTableSectionElement"),
        (table_row_proto, "HTMLTableRowElement"),
        (table_cell_proto, "HTMLTableCellElement"),
        (body_proto, "HTMLBodyElement"),
        (head_proto, "HTMLHeadElement"),
        (html_proto, "HTMLHtmlElement"),
        (title_proto, "HTMLTitleElement"),
        (node_list, "NodeList"),
        (html_collection, "HTMLCollection"),
        (dom_rect, "DOMRect"),
        (dom_implementation, "DOMImplementation"),
        (named_node_map, "NamedNodeMap"),
        (attr_proto, "Attr"),
    ];
    for &(proto, tag) in tags {
        install_to_string_tag(vm, host, proto, tag);
    }
}

