// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Live NodeList, HTMLCollection and DOMRect bindings plus named-node resolution.

use std::cell::Cell;
use wave_dom::NodeId;
use wind::atom::Atom;
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{MagicNativeFnPtr, NativeFnPtr, Vm};
use crate::state::{
    WaveWindState, install_accessor, install_ctor, install_data, install_method, make_js_array,
    type_error, with_state,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement, WaveNode};

use super::document::doc_root_for_this;
use super::dom_rect::{
    dom_rect_bottom, dom_rect_ctor, dom_rect_height, dom_rect_left, dom_rect_right,
    dom_rect_to_json, dom_rect_top, dom_rect_width, dom_rect_x, dom_rect_y,
};
use super::helpers::{
    arg, arg_str, arg_webidl_u32, attr_exists, attr_string, bool_of, ctor_illegal,
    element_children_of, f64_of, f64_to_u32, get_internal, get_prop, get_prop_str, global_proto,
    global_value, is_html_element, local_name_string, make_plain_object, opt_str, set_internal,
    set_prop, str_of, str_value, this_node, throw_dom_exception, wrap_node,
};
use super::iframe::iframe_content_window;
use super::install::DomProtos;

pub(super) fn list_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = collection_target_from_this(vm, host, this);
    refresh_collection_target(vm, host, target)?;
    let index = arg_webidl_u32(vm, host, args, 0);
    let value = if collection_items(vm, host, target).is_some() {
        collection_item_at(vm, host, target, index)?.unwrap_or(Value::UNDEFINED)
    } else {
        wind::vm::get_element(vm, host, target, Value::from_u32(index))?
    };
    if value.is_undefined() || value.is_null() {
        Ok(Value::NULL)
    } else {
        Ok(value)
    }
}

pub(super) fn list_named_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = collection_target_from_this(vm, host, this);
    refresh_collection_target(vm, host, target)?;
    let name = arg_str(vm, host, args, 0);
    if name.is_empty() {
        return Ok(Value::NULL);
    }
    if let Some(items) = collection_items(vm, host, target) {
        let kind = get_col_string(vm, host, target, "__ks_col_kind").unwrap_or_default();
        if kind == "attributes" {
            return Ok(named_lookup(vm, host, target, &name)?.unwrap_or(Value::NULL));
        }
        let length = js_array_len(vm, host, items);
        for i in 0..length {
            let item = wind::vm::get_element(vm, host, items, Value::from_u32(i))?;
            if node_has_name(vm, item, &name) {
                return Ok(item);
            }
        }
        return Ok(Value::NULL);
    }
    let length = get_prop(vm, host, target, "length")
        .ok()
        .map(|v| f64_to_u32(f64_of(vm, host, v)))
        .unwrap_or(0);
    for i in 0..length {
        let item = wind::vm::get_element(vm, host, target, Value::from_u32(i))?;
        if node_has_name(vm, item, &name) {
            return Ok(item);
        }
    }
    Ok(Value::NULL)
}

fn node_has_name(vm: &Vm, item: Value, name: &str) -> bool {
    let Some(node) = WaveWindState::unwrap_node(vm, item) else {
        return false;
    };
    attr_string(vm, node, "id").as_deref() == Some(name)
        || attr_string(vm, node, "name").as_deref() == Some(name)
}

pub(super) const NAMED_SEP: char = '\u{1f}';
pub(super) const COLLECTION_PROTO_INDEX_COUNT: u16 = 64;

/// Collections larger than this skip eager named-property getters to bound heap size.
const COLLECTION_NAMED_EAGER_LIMIT: usize = 1024;

thread_local! {
    static DOM_MUTATION_EPOCH: Cell<u64> = const { Cell::new(1) };
}

#[inline]
pub(crate) fn bump_dom_epoch() {
    DOM_MUTATION_EPOCH.with(|c| c.set(c.get().wrapping_add(1)));
}

#[inline]
pub(super) fn current_dom_epoch() -> u64 {
    DOM_MUTATION_EPOCH.with(|c| c.get())
}

pub(super) fn split_names(text: &str) -> Vec<String> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split(NAMED_SEP).map(|s| s.to_owned()).collect()
    }
}

pub(super) fn symbol_key_value(vm: &mut Vm, key: &str) -> Value {
    let sym = wind::builtins::symbol::symbol_for_key(vm, key);
    Value::from_symbol(sym)
}

pub(super) fn get_symbol_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: &str,
) -> Value {
    let sym = wind::builtins::symbol::symbol_for_key(vm, key);
    let atom = Atom::from_symbol(sym);
    wind::vm::get_property(vm, host, obj, atom).unwrap_or(Value::UNDEFINED)
}

pub(super) fn set_symbol_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: &str,
    value: Value,
) {
    let key_val = symbol_key_value(vm, key);
    let desc = PropDesc::data(value, true, false, true);
    let _ = wind::vm::define_own_property(vm, host, obj, key_val, &desc);
}

pub(super) fn named_list_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    owner: Value,
    key: &str,
) -> Value {
    if let Some(v) = get_internal(vm, host, owner, key)
        && v.is_object()
    {
        return v;
    }
    let arr = make_js_array(vm, host, &[], None);
    set_internal(vm, host, owner, key, arr);
    arr
}

pub(super) fn js_array_len(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, arr: Value) -> u32 {
    get_prop(vm, host, arr, "length")
        .ok()
        .map(|v| f64_to_u32(f64_of(vm, host, v)))
        .unwrap_or(0)
}

pub(super) fn named_index_lookup(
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

pub(super) fn named_index_assign(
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

pub(super) fn named_list_names(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    owner: Value,
    list_key: &str,
) -> Vec<String> {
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

pub(super) fn named_list_name_at(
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

pub(super) fn collection_length_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let target = collection_target_from_this(vm, host, this);
    refresh_collection_target(vm, host, target)?;
    if let Some(items) = collection_items(vm, host, target) {
        return Ok(Value::from_i32(js_array_len(vm, host, items) as i32));
    }
    let v = get_symbol_prop(vm, host, target, "__ks_col_len");
    if v.is_undefined() || v.is_null() {
        Ok(Value::from_i32(0))
    } else {
        Ok(v)
    }
}

pub(super) fn make_collection_object(vm: &mut Vm, collection: bool) -> Value {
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

pub(super) fn is_array_index_name(name: &str) -> bool {
    parse_array_index_name(name).is_some()
}

fn parse_array_index_name(name: &str) -> Option<u32> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = name.parse::<u64>().ok()?;
    if n >= u64::from(u32::MAX) || n.to_string() != name {
        return None;
    }
    Some(n as u32)
}

pub(super) fn collection_getter_value(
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
    let _ = wind::vm::set_element(
        vm,
        host,
        arr,
        Value::from_i32(i32::from(idx)),
        getter,
        false,
    );
    getter
}

pub(super) fn define_collection_index_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    idx: u16,
    enumerable: bool,
) {
    let getter =
        collection_getter_value(vm, host, "__ks_col_idx_getters", idx, collection_index_get);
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

pub(super) fn collection_index_get(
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

pub(super) fn collection_named_get(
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

fn push_collection_name(vm: &Vm, node: NodeId, attr: &str, names: &mut Vec<String>) {
    let Some(name) = attr_string(vm, node, attr) else {
        return;
    };
    if name.is_empty() || is_array_index_name(&name) || names.contains(&name) {
        return;
    }
    names.push(name);
}

pub(super) fn refresh_collection(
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
    for (i, &item) in items.iter().enumerate().skip(accessor_len) {
        let key = Value::from_i32(i as i32);
        let desc = PropDesc::data(item, false, true, true);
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
    if named && len <= COLLECTION_NAMED_EAGER_LIMIT {
        for &node in nodes {
            push_collection_name(vm, node, "id", &mut new_names);
            push_collection_name(vm, node, "name", &mut new_names);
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
        let Some(idx) =
            named_index_assign(vm, host, obj, "__ks_col_named_list", "__ks_col_nm_", name)
        else {
            continue;
        };
        let getter =
            collection_getter_value(vm, host, "__ks_col_name_getters", idx, collection_named_get);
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

pub(super) fn collection_nodes(vm: &Vm, root: NodeId, kind: &str) -> Vec<NodeId> {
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

pub(super) fn collection_refresh_if_stale(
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
    let root = NodeId::from_raw(root_raw).unwrap_or_else(|| with_state(|s| s.page.document_root()));
    let named = get_internal(vm, host, this, "__ks_col_named").is_some_and(|v| bool_of(vm, v));
    let nodes = collection_nodes(vm, root, &kind);
    refresh_collection(vm, host, this, &nodes, named)?;
    set_internal(
        vm,
        host,
        this,
        "__ks_col_epoch",
        Value::from_number(current),
    );
    Ok(())
}

pub(super) fn html_elements_by_tag(vm: &Vm, root: NodeId, tags: &[&str]) -> Vec<NodeId> {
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

pub(super) fn html_elements_with_name(vm: &Vm, root: NodeId, name: &str) -> Vec<NodeId> {
    let all = with_state(|s| s.page.get_elements_by_tag_name(root, "*"));
    all.into_iter()
        .filter(|&node| {
            is_html_element(vm, node) && attr_string(vm, node, "name").as_deref() == Some(name)
        })
        .collect()
}

pub(super) fn is_in_main_document(_vm: &Vm, node: NodeId) -> bool {
    with_state(|s| s.page.get_root_node(node) == s.page.document_root())
}

pub(super) fn named_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    nodes: &[NodeId],
    iframe_content_window_only: bool,
    via_name: bool,
) -> Value {
    if nodes.len() == 1 {
        let node = nodes[0];
        let is_iframe =
            is_html_element(vm, node) && local_name_string(vm, node).as_deref() == Some("iframe");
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

pub(super) fn resolve_window_named_nodes(vm: &Vm, name: &str) -> (Vec<NodeId>, bool) {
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

pub(super) fn resolve_doc_named_nodes(vm: &Vm, name: &str) -> Vec<NodeId> {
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

fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn key_string(vm: &mut Vm, key: Value) -> Option<String> {
    if !key.is_string() {
        return None;
    }
    Some(with_js_str(vm, key, |s| s.to_owned()))
}

fn is_internal_key(vm: &Vm, key: Value) -> bool {
    key.is_string() && with_js_str(vm, key, |s| s.starts_with("__ks_col_"))
}

fn get_col_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: &str,
) -> Option<String> {
    let value = get_internal(vm, host, target, key)?;
    if value.is_string() {
        Some(with_js_str(vm, value, |s| s.to_owned()))
    } else {
        None
    }
}

fn collection_items(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> Option<Value> {
    get_internal(vm, host, target, "__ks_col_items").filter(|v| v.is_object())
}

fn collection_target_from_this(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> Value {
    get_internal(vm, host, this, "__ks_col_target")
        .filter(|v| v.is_object())
        .unwrap_or(this)
}

fn refresh_collection_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> Result<(), JsError> {
    if get_internal(vm, host, target, "__ks_col_proxy").is_some() {
        refresh_proxy_collection(vm, host, target)
    } else {
        collection_refresh_if_stale(vm, host, target)
    }
}

fn collection_item_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    idx: u32,
) -> Result<Option<Value>, JsError> {
    let Some(items) = collection_items(vm, host, target) else {
        return Ok(None);
    };
    let len = js_array_len(vm, host, items);
    if idx >= len {
        return Ok(None);
    }
    let value = wind::vm::get_element(vm, host, items, Value::from_u32(idx))?;
    Ok(Some(value))
}

fn named_lookup(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
) -> Result<Option<Value>, JsError> {
    let Some(names_val) = get_internal(vm, host, target, "__ks_col_names") else {
        return Ok(None);
    };
    if !names_val.is_string() {
        return Ok(None);
    }
    let names = split_names(&with_js_str(vm, names_val, |s| s.to_owned()));
    let Some(pos) = names.iter().position(|n| n == name) else {
        return Ok(None);
    };
    let Some(vals) = get_internal(vm, host, target, "__ks_col_named_vals") else {
        return Ok(None);
    };
    if !vals.is_object() {
        return Ok(None);
    }
    let value = wind::vm::get_element(vm, host, vals, Value::from_u32(pos as u32))?;
    Ok(Some(value))
}

fn has_own_expando(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    if is_internal_key(vm, key) {
        return Ok(false);
    }
    let desc = wind::vm::get_own_property_desc(vm, host, target, key)?;
    Ok(desc.is_some())
}

fn prop_desc_to_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, desc: PropDesc) -> Value {
    let mut entries: Vec<(&str, Value)> = Vec::new();
    if let Some(value) = desc.value {
        entries.push(("value", value));
    }
    if let Some(get) = desc.get {
        entries.push(("get", get));
    }
    if let Some(set) = desc.set {
        entries.push(("set", set));
    }
    if let Some(writable) = desc.writable {
        entries.push(("writable", bool_value(writable)));
    }
    if let Some(enumerable) = desc.enumerable {
        entries.push(("enumerable", bool_value(enumerable)));
    }
    if let Some(configurable) = desc.configurable {
        entries.push(("configurable", bool_value(configurable)));
    }
    make_plain_object(vm, host, &entries)
}

fn own_field_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Option<Value> {
    let key = str_value(vm, name);
    let desc = wind::vm::get_own_property_desc(vm, host, obj, key)
        .ok()
        .flatten()?;
    desc.value
}

fn js_to_prop_desc(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value) -> PropDesc {
    PropDesc {
        value: own_field_value(vm, host, obj, "value"),
        get: own_field_value(vm, host, obj, "get"),
        set: own_field_value(vm, host, obj, "set"),
        writable: own_field_value(vm, host, obj, "writable").map(|v| bool_of(vm, v)),
        enumerable: own_field_value(vm, host, obj, "enumerable").map(|v| bool_of(vm, v)),
        configurable: own_field_value(vm, host, obj, "configurable").map(|v| bool_of(vm, v)),
    }
}

fn collection_handler(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    let key = vm.intern("__ks_collection_handler");
    if let Some(binding) = vm.global_binding(key)
        && binding.value.is_object()
    {
        return Ok(binding.value);
    }
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = None;
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let traps: [(&str, NativeFnPtr); 7] = [
        ("get", collection_trap_get),
        ("set", collection_trap_set),
        ("has", collection_trap_has),
        ("deleteProperty", collection_trap_delete),
        ("ownKeys", collection_trap_own_keys),
        ("getOwnPropertyDescriptor", collection_trap_get_own_desc),
        ("defineProperty", collection_trap_define),
    ];
    for (name, func) in traps {
        let atom = vm.intern(name);
        let function = vm.register_native(atom, func);
        install_data(vm, host, id, name, function, true, false, true);
    }
    let handler = Value::from_object(id);
    vm.declare_global(key, handler, true);
    Ok(handler)
}

fn create_proxy(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    handler: Value,
) -> Result<Value, JsError> {
    let proxy_ctor = global_value(vm, host, "Proxy");
    if !proxy_ctor.is_object() {
        return Err(JsError::new(ErrorKind::TypeError, "Proxy is not available"));
    }
    vm.construct_value_with_target(host, proxy_ctor, &[target, handler], proxy_ctor)
}

fn make_collection_target(vm: &mut Vm, proto: Option<ObjectId>) -> Value {
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    Value::from_object(id)
}

fn new_proxy_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Option<ObjectId>,
    root: NodeId,
    kind: &str,
    named: bool,
    extra: &[(&str, Value)],
) -> Result<Value, JsError> {
    let target = make_collection_target(vm, proto);
    let kind_val = str_value(vm, kind);
    set_internal(vm, host, target, "__ks_col_kind", kind_val);
    set_internal(
        vm,
        host,
        target,
        "__ks_col_root",
        Value::from_number(root.raw() as f64),
    );
    set_internal(vm, host, target, "__ks_col_named", bool_value(named));
    set_internal(vm, host, target, "__ks_col_epoch", Value::from_number(-1.0));
    for &(key, value) in extra {
        set_internal(vm, host, target, key, value);
    }
    let handler = collection_handler(vm, host)?;
    let proxy = create_proxy(vm, host, target, handler)?;
    set_internal(vm, host, target, "__ks_col_proxy", proxy);
    refresh_proxy_collection(vm, host, target)?;
    Ok(proxy)
}

pub(super) fn node_child_nodes_live(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
) -> Result<Value, JsError> {
    if let Some(value) = get_internal(vm, host, this, "__ks_child_nodes")
        && value.is_object()
    {
        return Ok(value);
    }
    let proto = with_state(|s| s.protos.node_list);
    let value = new_proxy_collection(vm, host, proto, node, "child_nodes", false, &[])?;
    set_internal(vm, host, this, "__ks_child_nodes", value);
    Ok(value)
}

pub(super) fn collection_by_tag_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root: NodeId,
    tag: &str,
) -> Result<Value, JsError> {
    let tag_val = str_value(vm, tag);
    let proto = with_state(|s| s.protos.html_collection);
    new_proxy_collection(
        vm,
        host,
        proto,
        root,
        "tag",
        true,
        &[("__ks_col_tag", tag_val)],
    )
}

pub(super) fn collection_by_class_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root: NodeId,
    names: &str,
) -> Result<Value, JsError> {
    let class_val = str_value(vm, names);
    let proto = with_state(|s| s.protos.html_collection);
    new_proxy_collection(
        vm,
        host,
        proto,
        root,
        "class",
        true,
        &[("__ks_col_class", class_val)],
    )
}

pub(super) fn collection_by_tag_name_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root: NodeId,
    ns: Option<String>,
    local: &str,
) -> Result<Value, JsError> {
    let ns_val = match ns.as_deref() {
        Some(uri) => str_value(vm, uri),
        None => Value::NULL,
    };
    let local_val = str_value(vm, local);
    let proto = with_state(|s| s.protos.html_collection);
    new_proxy_collection(
        vm,
        host,
        proto,
        root,
        "tag_ns",
        true,
        &[("__ks_col_ns", ns_val), ("__ks_col_local", local_val)],
    )
}

pub(super) fn doc_get_elements_by_tag_name_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let tag = arg_str(vm, host, args, 0);
    collection_by_tag_name(vm, host, root, &tag)
}

pub(super) fn doc_get_elements_by_class_name_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let names = arg_str(vm, host, args, 0);
    collection_by_class_name(vm, host, root, &names)
}

pub(super) fn doc_get_elements_by_tag_name_ns_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let ns = opt_str(vm, host, args, 0).filter(|s| !s.is_empty());
    let local = arg_str(vm, host, args, 1);
    collection_by_tag_name_ns(vm, host, root, ns, &local)
}

pub(super) fn element_attributes_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(value) = get_internal(vm, host, this, "__ks_attributes_map")
        && value.is_object()
    {
        return Ok(value);
    }
    let proto = global_proto(vm, host, "NamedNodeMap");
    let value = new_proxy_collection(vm, host, proto, node, "attributes", true, &[])?;
    set_internal(vm, host, this, "__ks_attributes_map", value);
    Ok(value)
}

struct AttrParts {
    name: String,
    local_name: String,
    namespace_uri: Option<String>,
    value: String,
}

fn named_node_map_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<NodeId, JsError> {
    let target = collection_target_from_this(vm, host, this);
    let kind = get_col_string(vm, host, target, "__ks_col_kind").unwrap_or_default();
    if kind != "attributes" {
        return Err(type_error("Illegal invocation"));
    }
    let raw = get_internal(vm, host, target, "__ks_col_root")
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0) as u32;
    NodeId::from_raw(raw).ok_or_else(|| type_error("Illegal invocation"))
}

fn null_or_str(vm: &mut Vm, text: Option<&str>) -> Value {
    match text {
        Some(text) => str_value(vm, text),
        None => Value::NULL,
    }
}

fn optional_str(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Option<String> {
    if value.is_nullish() {
        return None;
    }
    let text = str_of(vm, host, value);
    (!text.is_empty()).then_some(text)
}

fn attr_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    attr: Value,
) -> Result<AttrParts, JsError> {
    let is_attr = attr.is_object()
        && get_prop(vm, host, attr, "nodeType")
            .ok()
            .and_then(|value| value.as_i32())
            == Some(2);
    if !is_attr {
        return Err(type_error("The provided value is not of type 'Attr'."));
    }
    let name = get_prop_str(vm, host, attr, "name");
    let mut local_name = get_prop_str(vm, host, attr, "localName");
    if local_name.is_empty() {
        local_name = name.rsplit(':').next().unwrap_or(&name).to_owned();
    }
    let raw_ns = get_prop(vm, host, attr, "namespaceURI").unwrap_or(Value::NULL);
    let namespace_uri = optional_str(vm, host, raw_ns);
    let value = get_prop(vm, host, attr, "value")
        .ok()
        .map(|value| str_of(vm, host, value))
        .unwrap_or_default();
    Ok(AttrParts {
        name,
        local_name,
        namespace_uri,
        value,
    })
}

fn attr_in_use(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, attr: Value, node: NodeId) -> bool {
    let Ok(owner) = get_prop(vm, host, attr, "ownerElement") else {
        return false;
    };
    if owner.is_nullish() {
        return false;
    }
    WaveWindState::unwrap_node(vm, owner) != Some(node)
}

fn named_node_map_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    attr: Value,
) -> Result<Value, JsError> {
    let node = named_node_map_node(vm, host, this)?;
    let parts = attr_parts(vm, host, attr)?;
    if attr_in_use(vm, host, attr, node) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InUseAttributeError",
            "The attribute is already in use.",
        ));
    }
    let element = wrap_node(vm, node);
    let ns_value = null_or_str(vm, parts.namespace_uri.as_deref());
    let local_value = str_value(vm, &parts.local_name);
    let previous = super::element_attrs::element_get_attribute_node_ns(
        vm,
        host,
        element,
        &[ns_value, local_value],
    )?;
    let old_value = if previous.is_null() {
        None
    } else {
        Some(get_prop_str(vm, host, previous, "value"))
    };
    let name_value = str_value(vm, &parts.name);
    let value_value = str_value(vm, &parts.value);
    match parts.namespace_uri.as_deref() {
        Some(uri) => {
            let uri_value = str_value(vm, uri);
            super::element_attrs::element_set_attribute_ns(
                vm,
                host,
                element,
                &[uri_value, name_value, value_value],
            )?;
        }
        None => {
            super::element_attrs::element_set_attribute(
                vm,
                host,
                element,
                &[name_value, value_value],
            )?;
        }
    }
    let _ = set_prop(vm, host, attr, "ownerElement", element);
    let mut callback_name = parts.local_name.clone();
    if parts.namespace_uri.is_none() && is_html_element(vm, node) {
        callback_name.make_ascii_lowercase();
    }
    WaveWindState::notify_custom_element_attribute(
        vm,
        host,
        node,
        &callback_name,
        old_value.as_deref(),
        Some(parts.value.as_str()),
        parts.namespace_uri.as_deref(),
    );
    if previous.is_null() {
        return Ok(Value::NULL);
    }
    let _ = set_prop(vm, host, previous, "ownerElement", Value::NULL);
    Ok(previous)
}

pub(super) fn named_node_map_get_named_item_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = named_node_map_node(vm, host, this)?;
    let element = wrap_node(vm, node);
    super::element_attrs::element_get_attribute_node_ns(vm, host, element, args)
}

pub(super) fn named_node_map_set_named_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    named_node_map_set(vm, host, this, arg(args, 0))
}

pub(super) fn named_node_map_set_named_item_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    named_node_map_set(vm, host, this, arg(args, 0))
}

fn named_node_map_remove(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    namespace_scoped: bool,
) -> Result<Value, JsError> {
    let node = named_node_map_node(vm, host, this)?;
    let element = wrap_node(vm, node);
    let attr = if namespace_scoped {
        super::element_attrs::element_get_attribute_node_ns(vm, host, element, args)?
    } else {
        super::element_attrs::element_get_attribute_node(vm, host, element, args)?
    };
    if attr.is_null() {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotFoundError",
            "The attribute was not found.",
        ));
    }
    let mut local_name = get_prop_str(vm, host, attr, "localName");
    if local_name.is_empty() {
        local_name = get_prop_str(vm, host, attr, "name");
    }
    let old_value = get_prop_str(vm, host, attr, "value");
    let raw_ns = get_prop(vm, host, attr, "namespaceURI").unwrap_or(Value::NULL);
    let namespace_uri = optional_str(vm, host, raw_ns);
    if namespace_scoped {
        super::element_attrs::element_remove_attribute_ns(vm, host, element, args)?;
    } else {
        super::element_attrs::element_remove_attribute(vm, host, element, args)?;
    }
    let _ = set_prop(vm, host, attr, "ownerElement", Value::NULL);
    if !namespace_scoped && is_html_element(vm, node) {
        local_name.make_ascii_lowercase();
    }
    WaveWindState::notify_custom_element_attribute(
        vm,
        host,
        node,
        &local_name,
        Some(old_value.as_str()),
        None,
        namespace_uri.as_deref(),
    );
    Ok(attr)
}

pub(super) fn named_node_map_remove_named_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    named_node_map_remove(vm, host, this, args, false)
}

pub(super) fn named_node_map_remove_named_item_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    named_node_map_remove(vm, host, this, args, true)
}

fn collection_nodes_for(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    kind: &str,
    root: NodeId,
) -> Vec<NodeId> {
    match kind {
        "tag" => {
            let tag = get_col_string(vm, host, target, "__ks_col_tag").unwrap_or_default();
            collect_by_tag(vm, root, &tag)
        }
        "tag_ns" => {
            let ns = get_col_string(vm, host, target, "__ks_col_ns");
            let local = get_col_string(vm, host, target, "__ks_col_local").unwrap_or_default();
            collect_by_tag_ns(vm, root, ns.as_deref(), &local)
        }
        "class" => {
            let names = get_col_string(vm, host, target, "__ks_col_class").unwrap_or_default();
            with_state(|s| s.page.get_elements_by_class_name(root, &names))
        }
        "children" => element_children_of(vm, root),
        "child_nodes" => with_state(|s| s.page.child_nodes(root)),
        _ => collection_nodes(vm, root, kind),
    }
}

fn collect_by_tag(vm: &mut Vm, root: NodeId, tag: &str) -> Vec<NodeId> {
    let all = with_state(|s| s.page.get_elements_by_tag_name(root, "*"));
    if tag == "*" {
        return all;
    }
    all.into_iter()
        .filter(|&node| {
            let local = local_name_string(vm, node).unwrap_or_default();
            if is_html_element(vm, node) {
                local.eq_ignore_ascii_case(tag)
            } else {
                local == tag
            }
        })
        .collect()
}

fn collect_by_tag_ns(vm: &mut Vm, root: NodeId, ns: Option<&str>, local: &str) -> Vec<NodeId> {
    let all = with_state(|s| s.page.get_elements_by_tag_name(root, "*"));
    all.into_iter()
        .filter(|&node| {
            let node_local = local_name_string(vm, node).unwrap_or_default();
            if local != "*" && node_local != local {
                return false;
            }
            if ns == Some("*") {
                return true;
            }
            let node_ns = with_state(|s| {
                s.page.doc.element_namespace(node).map(|n| {
                    if n.is_empty() {
                        String::new()
                    } else {
                        let s: &str = n.as_ref();
                        s.to_owned()
                    }
                })
            });
            let node_ns = node_ns.filter(|uri| !uri.is_empty());
            match ns {
                None => node_ns.is_none(),
                Some(uri) => node_ns.as_deref() == Some(uri),
            }
        })
        .collect()
}

fn html_named_pairs(vm: &mut Vm, nodes: &[NodeId], items: &[Value]) -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = Vec::new();
    for (index, &node) in nodes.iter().enumerate() {
        if !is_html_element(vm, node) {
            continue;
        }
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
            if parse_array_index_name(&name).is_some() || out.iter().any(|(n, _)| *n == name) {
                continue;
            }
            out.push((name, items[index]));
        }
    }
    out
}

fn build_attr_items(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
) -> Vec<(String, Value)> {
    let this = wrap_node(vm, node);
    let Ok(array) = super::element::element_attributes(vm, host, this, &[]) else {
        return Vec::new();
    };
    let len = js_array_len(vm, host, array);
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        let Ok(item) = wind::vm::get_element(vm, host, array, Value::from_u32(i)) else {
            continue;
        };
        let name = get_prop(vm, host, item, "name")
            .ok()
            .map(|v| str_of(vm, host, v))
            .unwrap_or_default();
        out.push((name, item));
    }
    out
}

type CollectionItems = (Vec<Value>, Vec<(String, Value)>);

fn build_proxy_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    kind: &str,
    root: NodeId,
    named: bool,
) -> Result<CollectionItems, JsError> {
    if kind == "attributes" {
        let pairs = build_attr_items(vm, host, root);
        let items: Vec<Value> = pairs.iter().map(|(_, value)| *value).collect();
        let named_pairs = pairs
            .into_iter()
            .filter(|(name, _)| !name.is_empty())
            .collect();
        return Ok((items, named_pairs));
    }
    let nodes = collection_nodes_for(vm, host, target, kind, root);
    let items: Vec<Value> = nodes.iter().map(|&node| wrap_node(vm, node)).collect();
    let named_pairs = if named {
        html_named_pairs(vm, &nodes, &items)
    } else {
        Vec::new()
    };
    Ok((items, named_pairs))
}

fn refresh_proxy_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> Result<(), JsError> {
    if get_internal(vm, host, target, "__ks_col_proxy").is_none() {
        return Ok(());
    }
    let Some(kind_val) = get_internal(vm, host, target, "__ks_col_kind") else {
        return Ok(());
    };
    if !kind_val.is_string() {
        return Ok(());
    }
    let stored = get_internal(vm, host, target, "__ks_col_epoch")
        .and_then(|v| v.as_f64())
        .unwrap_or(-1.0);
    let current = current_dom_epoch() as f64;
    if stored == current {
        return Ok(());
    }
    let kind = with_js_str(vm, kind_val, |s| s.to_owned());
    let root_raw = get_internal(vm, host, target, "__ks_col_root")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as u32;
    let root = NodeId::from_raw(root_raw).unwrap_or_else(|| with_state(|s| s.page.document_root()));
    let named = get_internal(vm, host, target, "__ks_col_named").is_some_and(|v| bool_of(vm, v));
    let (items, named_pairs) = build_proxy_collection(vm, host, target, &kind, root, named)?;
    let items_arr = make_js_array(vm, host, &items, None);
    set_internal(vm, host, target, "__ks_col_items", items_arr);
    let names: Vec<String> = named_pairs.iter().map(|(name, _)| name.clone()).collect();
    let values: Vec<Value> = named_pairs.iter().map(|(_, value)| *value).collect();
    let sep = NAMED_SEP.to_string();
    let names_val = str_value(vm, &names.join(&sep));
    set_internal(vm, host, target, "__ks_col_names", names_val);
    let vals_arr = make_js_array(vm, host, &values, None);
    set_internal(vm, host, target, "__ks_col_named_vals", vals_arr);
    set_internal(
        vm,
        host,
        target,
        "__ks_col_epoch",
        Value::from_number(current),
    );
    Ok(())
}

fn collection_length_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    receiver: Value,
) -> Result<Value, JsError> {
    if let Some(proxy) = get_internal(vm, host, target, "__ks_col_proxy")
        && proxy.is_object()
        && receiver.to_bits() != proxy.to_bits()
    {
        return Err(JsError::new(ErrorKind::TypeError, "Illegal invocation"));
    }
    let len = collection_items(vm, host, target)
        .map(|items| js_array_len(vm, host, items))
        .unwrap_or(0);
    Ok(Value::from_i32(len as i32))
}

fn collection_trap_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let receiver = arg(args, 2);
    if let Some(sym) = key.as_symbol() {
        return wind::vm::get_property(vm, host, target, Atom::from_symbol(sym));
    }
    let Some(text) = key_string(vm, key) else {
        return Ok(Value::UNDEFINED);
    };
    if text == "__ks_col_target" {
        return Ok(target);
    }
    refresh_proxy_collection(vm, host, target)?;
    if text == "length" {
        return collection_length_value(vm, host, target, receiver);
    }
    let atom = vm.intern(&text);
    if text.starts_with("__ks_col_") {
        return wind::vm::get_property(vm, host, target, atom);
    }
    if has_own_expando(vm, host, target, key)? {
        return wind::vm::get_property(vm, host, target, atom);
    }
    if let Some(idx) = parse_array_index_name(&text) {
        return Ok(collection_item_at(vm, host, target, idx)?.unwrap_or(Value::UNDEFINED));
    }
    if let Some(value) = named_lookup(vm, host, target, &text)? {
        return Ok(value);
    }
    wind::vm::get_property(vm, host, target, atom)
}

fn collection_trap_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let value = arg(args, 2);
    let receiver = arg(args, 3);
    if let Some(proxy) = get_internal(vm, host, target, "__ks_col_proxy")
        && proxy.is_object()
        && receiver.to_bits() != proxy.to_bits()
    {
        let desc = PropDesc::data(value, true, true, true);
        let ok = wind::vm::define_own_property(vm, host, receiver, key, &desc)?;
        return Ok(bool_value(ok));
    }
    if let Some(sym) = key.as_symbol() {
        let ok = wind::vm::set_property(vm, host, target, Atom::from_symbol(sym), value, false)?;
        return Ok(bool_value(ok));
    }
    let Some(text) = key_string(vm, key) else {
        return Ok(Value::FALSE);
    };
    refresh_proxy_collection(vm, host, target)?;
    if text == "length" || text.starts_with("__ks_col_") {
        return Ok(Value::FALSE);
    }
    let atom = vm.intern(&text);
    if has_own_expando(vm, host, target, key)? {
        let ok = wind::vm::set_property(vm, host, target, atom, value, false)?;
        return Ok(bool_value(ok));
    }
    if parse_array_index_name(&text).is_some() {
        return Ok(Value::FALSE);
    }
    if named_lookup(vm, host, target, &text)?.is_some() {
        return Ok(Value::FALSE);
    }
    let desc = PropDesc::data(value, true, true, true);
    let ok = wind::vm::define_own_property(vm, host, target, key, &desc)?;
    Ok(bool_value(ok))
}

fn collection_trap_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    if let Some(sym) = key.as_symbol() {
        let present = wind::vm::has_property(vm, host, target, Atom::from_symbol(sym))?;
        return Ok(bool_value(present));
    }
    let Some(text) = key_string(vm, key) else {
        return Ok(Value::FALSE);
    };
    if text.starts_with("__ks_col_") {
        return Ok(Value::FALSE);
    }
    refresh_proxy_collection(vm, host, target)?;
    if let Some(idx) = parse_array_index_name(&text) {
        let present = collection_item_at(vm, host, target, idx)?.is_some();
        return Ok(bool_value(present));
    }
    if named_lookup(vm, host, target, &text)?.is_some() {
        return Ok(Value::TRUE);
    }
    let atom = vm.intern(&text);
    let present = wind::vm::has_property(vm, host, target, atom)?;
    Ok(bool_value(present))
}

fn collection_trap_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    if key.is_symbol() {
        let ok = wind::vm::delete_element(vm, host, target, key)?;
        return Ok(bool_value(ok));
    }
    let Some(text) = key_string(vm, key) else {
        return Ok(Value::TRUE);
    };
    if text.starts_with("__ks_col_") {
        return Ok(Value::FALSE);
    }
    refresh_proxy_collection(vm, host, target)?;
    if has_own_expando(vm, host, target, key)? {
        let ok = wind::vm::delete_element(vm, host, target, key)?;
        return Ok(bool_value(ok));
    }
    if let Some(idx) = parse_array_index_name(&text) {
        let in_range = collection_item_at(vm, host, target, idx)?.is_some();
        return Ok(bool_value(!in_range));
    }
    if named_lookup(vm, host, target, &text)?.is_some() {
        return Ok(Value::FALSE);
    }
    Ok(Value::TRUE)
}

fn collection_trap_own_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    refresh_proxy_collection(vm, host, target)?;
    let mut keys: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let len = collection_items(vm, host, target)
        .map(|items| js_array_len(vm, host, items))
        .unwrap_or(0);
    for i in 0..len {
        let text = i.to_string();
        seen.push(text.clone());
        keys.push(intern_js_str(vm, &text));
    }
    if let Some(names_val) = get_internal(vm, host, target, "__ks_col_names")
        && names_val.is_string()
    {
        let names = split_names(&with_js_str(vm, names_val, |s| s.to_owned()));
        for name in names {
            if seen.contains(&name) {
                continue;
            }
            seen.push(name.clone());
            keys.push(intern_js_str(vm, &name));
        }
    }
    let mut symbols: Vec<Value> = Vec::new();
    for key in wind::vm::own_property_keys(vm, host, target)? {
        if key.is_symbol() {
            symbols.push(key);
            continue;
        }
        let text = with_js_str(vm, key, |s| s.to_owned());
        if text.starts_with("__ks_col_") || seen.contains(&text) {
            continue;
        }
        seen.push(text);
        keys.push(key);
    }
    keys.extend(symbols);
    Ok(make_js_array(vm, host, &keys, None))
}

fn collection_trap_get_own_desc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    if key.is_symbol() {
        let desc = wind::vm::get_own_property_desc(vm, host, target, key)?;
        return Ok(desc
            .map(|d| prop_desc_to_js(vm, host, d))
            .unwrap_or(Value::UNDEFINED));
    }
    let Some(text) = key_string(vm, key) else {
        return Ok(Value::UNDEFINED);
    };
    if text.starts_with("__ks_col_") {
        return Ok(Value::UNDEFINED);
    }
    refresh_proxy_collection(vm, host, target)?;
    if has_own_expando(vm, host, target, key)? {
        let desc = wind::vm::get_own_property_desc(vm, host, target, key)?;
        return Ok(desc
            .map(|d| prop_desc_to_js(vm, host, d))
            .unwrap_or(Value::UNDEFINED));
    }
    if let Some(idx) = parse_array_index_name(&text) {
        let Some(item) = collection_item_at(vm, host, target, idx)? else {
            return Ok(Value::UNDEFINED);
        };
        let desc = PropDesc::data(item, false, true, true);
        return Ok(prop_desc_to_js(vm, host, desc));
    }
    let Some(item) = named_lookup(vm, host, target, &text)? else {
        return Ok(Value::UNDEFINED);
    };
    let desc = PropDesc::data(item, false, false, true);
    Ok(prop_desc_to_js(vm, host, desc))
}

fn collection_trap_define(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let desc_obj = arg(args, 2);
    let desc = js_to_prop_desc(vm, host, desc_obj);
    if key.is_symbol() {
        let ok = wind::vm::define_own_property(vm, host, target, key, &desc)?;
        return Ok(bool_value(ok));
    }
    let Some(text) = key_string(vm, key) else {
        return Ok(Value::FALSE);
    };
    if text.starts_with("__ks_col_") {
        return Ok(Value::FALSE);
    }
    refresh_proxy_collection(vm, host, target)?;
    if has_own_expando(vm, host, target, key)? {
        let ok = wind::vm::define_own_property(vm, host, target, key, &desc)?;
        return Ok(bool_value(ok));
    }
    if parse_array_index_name(&text).is_some() {
        return Ok(Value::FALSE);
    }
    if named_lookup(vm, host, target, &text)?.is_some() {
        return Ok(Value::FALSE);
    }
    let ok = wind::vm::define_own_property(vm, host, target, key, &desc)?;
    Ok(bool_value(ok))
}

fn dataset_kebab_to_camel(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut chars = key.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '-' && chars.peek().is_some_and(|c| c.is_ascii_lowercase()) {
            if let Some(next) = chars.next() {
                out.push(next.to_ascii_uppercase());
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn dataset_handler(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
) -> Result<Value, JsError> {
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = None;
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let traps: [(&str, NativeFnPtr); 7] = [
        ("get", dataset_trap_get),
        ("set", dataset_trap_set),
        ("has", dataset_trap_has),
        ("deleteProperty", dataset_trap_delete),
        ("ownKeys", dataset_trap_own_keys),
        ("getOwnPropertyDescriptor", dataset_trap_get_own_desc),
        ("defineProperty", dataset_trap_define),
    ];
    for (name, func) in traps {
        let atom = vm.intern(name);
        let function = vm.register_native(atom, func);
        install_data(vm, host, id, name, function, true, false, true);
    }
    let handler = Value::from_object(id);
    set_internal(
        vm,
        host,
        handler,
        "__ks_dataset_node",
        Value::from_number(node.raw() as f64),
    );
    Ok(handler)
}

pub(super) fn element_dataset_proxy(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(value) = get_internal(vm, host, this, "__ks_dataset_proxy")
        && value.is_object()
    {
        return Ok(value);
    }
    let target = super::html_element::html_dataset_get(vm, host, this, &[])?;
    if !target.is_object() {
        return Ok(target);
    }
    let handler = dataset_handler(vm, host, node)?;
    let proxy = create_proxy(vm, host, target, handler)?;
    set_internal(vm, host, this, "__ks_dataset_proxy", proxy);
    Ok(proxy)
}

fn dataset_trap_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let atom = if let Some(sym) = key.as_symbol() {
        Atom::from_symbol(sym)
    } else {
        let Some(text) = key_string(vm, key) else {
            return Ok(Value::UNDEFINED);
        };
        vm.intern(&text)
    };
    wind::vm::get_property(vm, host, target, atom)
}

fn dataset_trap_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let value = arg(args, 2);
    let atom = if let Some(sym) = key.as_symbol() {
        Atom::from_symbol(sym)
    } else {
        let Some(text) = key_string(vm, key) else {
            return Ok(Value::FALSE);
        };
        vm.intern(&text)
    };
    let ok = wind::vm::set_property(vm, host, target, atom, value, false)?;
    Ok(bool_value(ok))
}

fn dataset_trap_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let present = wind::vm::has_element(vm, host, target, key)?;
    Ok(bool_value(present))
}

fn dataset_trap_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let ok = wind::vm::delete_element(vm, host, target, key)?;
    Ok(bool_value(ok))
}

fn dataset_trap_own_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = get_internal(vm, host, this, "__ks_dataset_node")
        .and_then(|v| v.as_f64())
        .map(|n| n as u32);
    let Some(node) = raw.and_then(NodeId::from_raw) else {
        return Ok(make_js_array(vm, host, &[], None));
    };
    let attrs = with_state(|s| s.page.attribute_names(node));
    let mut keys: Vec<Value> = Vec::new();
    for name in attrs {
        let Some(rest) = name.strip_prefix("data-") else {
            continue;
        };
        let camel = dataset_kebab_to_camel(rest);
        keys.push(intern_js_str(vm, &camel));
    }
    Ok(make_js_array(vm, host, &keys, None))
}

fn dataset_trap_get_own_desc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let desc = wind::vm::get_own_property_desc(vm, host, target, key)?;
    Ok(desc
        .map(|d| prop_desc_to_js(vm, host, d))
        .unwrap_or(Value::UNDEFINED))
}

fn dataset_trap_define(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let desc_obj = arg(args, 2);
    let desc = js_to_prop_desc(vm, host, desc_obj);
    let ok = wind::vm::define_own_property(vm, host, target, key, &desc)?;
    Ok(bool_value(ok))
}

fn well_known_symbol(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> Option<Value> {
    let symbol_ctor = global_value(vm, host, "Symbol");
    if !symbol_ctor.is_object() {
        return None;
    }
    get_prop(vm, host, symbol_ctor, name)
        .ok()
        .filter(|v| !v.is_undefined())
}

fn install_array_iterator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    let Some(array_proto) = vm.intrinsics.array_proto else {
        return;
    };
    let Some(symbol) = well_known_symbol(vm, host, "iterator") else {
        return;
    };
    let desc = wind::vm::get_own_property_desc(vm, host, Value::from_object(array_proto), symbol)
        .ok()
        .flatten();
    let Some(func) = desc.and_then(|d| d.value) else {
        return;
    };
    let data = PropDesc::data(func, true, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(proto), symbol, &data);
}

pub(super) fn install_collections_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    // ---- NodeList / HTMLCollection / NamedNodeMap / DOMRect ----
    if let Some(object_proto) = vm.intrinsics.object_proto
        && vm.heap.header(protos.html_collection).proto != Some(object_proto)
    {
        let mut header = vm.heap.header(protos.html_collection);
        header.proto = Some(object_proto);
        vm.heap.set_header(protos.html_collection, &header);
    }
    for proto in [
        protos.node_list,
        protos.html_collection,
        protos.named_node_map,
    ] {
        install_method(vm, host, proto, "item", list_item);
        install_method(vm, host, proto, "namedItem", list_named_item);
        install_accessor(vm, host, proto, "length", Some(collection_length_get), None);
    }
    for (name, func) in [
        ("getNamedItem", list_named_item as NativeFnPtr),
        (
            "getNamedItemNS",
            named_node_map_get_named_item_ns as NativeFnPtr,
        ),
        ("setNamedItem", named_node_map_set_named_item as NativeFnPtr),
        (
            "setNamedItemNS",
            named_node_map_set_named_item_ns as NativeFnPtr,
        ),
        (
            "removeNamedItem",
            named_node_map_remove_named_item as NativeFnPtr,
        ),
        (
            "removeNamedItemNS",
            named_node_map_remove_named_item_ns as NativeFnPtr,
        ),
    ] {
        install_method(vm, host, protos.named_node_map, name, func);
    }
    for (name, func) in [
        ("item", list_item as NativeFnPtr),
        ("namedItem", list_named_item as NativeFnPtr),
    ] {
        let atom = vm.intern(name);
        let f = vm.register_native(atom, func);
        install_data(vm, host, protos.html_collection, name, f, true, true, true);
    }
    install_array_iterator(vm, host, protos.html_collection);
    install_array_iterator(vm, host, protos.named_node_map);
    install_ctor(vm, host, "NodeList", protos.node_list, ctor_illegal);
    install_ctor(
        vm,
        host,
        "HTMLCollection",
        protos.html_collection,
        ctor_illegal,
    );
    for proto in [protos.node_list, protos.html_collection] {
        let proto_val = Value::from_object(proto);
        for idx in 0..COLLECTION_PROTO_INDEX_COUNT {
            define_collection_index_accessor(vm, host, proto_val, idx, false);
        }
    }

    install_accessor(vm, host, protos.dom_rect, "x", Some(dom_rect_x), None);
    install_accessor(vm, host, protos.dom_rect, "y", Some(dom_rect_y), None);
    install_accessor(
        vm,
        host,
        protos.dom_rect,
        "width",
        Some(dom_rect_width),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.dom_rect,
        "height",
        Some(dom_rect_height),
        None,
    );
    install_accessor(vm, host, protos.dom_rect, "top", Some(dom_rect_top), None);
    install_accessor(
        vm,
        host,
        protos.dom_rect,
        "right",
        Some(dom_rect_right),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.dom_rect,
        "bottom",
        Some(dom_rect_bottom),
        None,
    );
    install_accessor(vm, host, protos.dom_rect, "left", Some(dom_rect_left), None);
    install_method(vm, host, protos.dom_rect, "toJSON", dom_rect_to_json);
    install_ctor(vm, host, "DOMRect", protos.dom_rect, dom_rect_ctor);
}
