// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Live NodeList, HTMLCollection and DOMRect bindings plus named-node resolution.

use std::cell::Cell;
use wave_dom::NodeId;
use wind::atom::Atom;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::Value;
use wind::vm::{MagicNativeFnPtr, NativeFnPtr, Vm};
use crate::state::{
    WaveWindState, install_accessor, install_ctor, install_data, install_method, make_js_array,
    with_state,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement, WaveNode};

use super::dom_rect::{
    dom_rect_bottom, dom_rect_ctor, dom_rect_height, dom_rect_left, dom_rect_right,
    dom_rect_to_json, dom_rect_top, dom_rect_width, dom_rect_x, dom_rect_y,
};
use super::helpers::{
    arg_i32, arg_str, attr_exists, attr_string, bool_of, ctor_illegal, f64_of, f64_to_u32,
    get_internal, get_prop, is_html_element, local_name_string, set_internal, str_value, wrap_node,
};
use super::iframe::iframe_content_window;
use super::install::DomProtos;

pub(super) fn list_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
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

pub(super) fn list_named_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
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

pub(super) const NAMED_SEP: char = '\u{1f}';
pub(super) const COLLECTION_PROTO_INDEX_COUNT: u16 = 64;

thread_local! {
    static DOM_MUTATION_EPOCH: Cell<u64> = const { Cell::new(1) };
}

#[inline]
pub(super) fn bump_dom_epoch() {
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
    collection_refresh_if_stale(vm, host, this)?;
    let v = get_symbol_prop(vm, host, this, "__ks_col_len");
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
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_digit())
        && name
            .parse::<u32>()
            .is_ok_and(|n| n.to_string().as_str() == name)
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

pub(super) fn install_collections_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    // ---- NodeList / HTMLCollection / DOMRect ----
    for proto in [protos.node_list, protos.html_collection] {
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
        install_data(vm, host, protos.html_collection, name, f, true, true, true);
    }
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
