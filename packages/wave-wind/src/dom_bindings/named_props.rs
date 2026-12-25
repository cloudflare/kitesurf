// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document and Window named-property getters, syncing and subtree registration.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::Value;
use wind::vm::{MagicNativeFnPtr, Vm};
use crate::state::with_state;
use crate::strings::intern_js_str;
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::collections::{
    bump_dom_epoch, is_in_main_document, named_index_assign, named_index_lookup,
    named_list_name_at, named_list_names, named_value, resolve_doc_named_nodes,
    resolve_window_named_nodes,
};
use super::helpers::{
    arg, attr_string, first_child_of, global_value, local_name_string, next_sibling_of,
    set_internal, wrap_node,
};
use super::iframe::ensure_ctor_name;

pub(super) fn install_named_getter(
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

pub(super) fn ensure_named_getter(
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

pub(super) fn remove_named_getter(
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

pub(super) fn named_window_prop_getter(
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

pub(super) fn named_window_prop_setter(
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

pub(super) fn named_doc_prop_getter(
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

pub(super) fn named_doc_prop_setter(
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

fn has_named_attr(page: &WavePage, node: NodeId) -> bool {
    page.has_attribute(node, &markup5ever::local_name!("id"))
        || page.has_attribute(node, &markup5ever::local_name!("name"))
}

pub(super) fn register_named_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc_val: Value,
    node: NodeId,
) {
    if !with_state(|s| has_named_attr(&s.page, node)) {
        return;
    }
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

pub(super) fn register_named_subtree(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, root: NodeId) {
    let skip_leaf =
        with_state(|s| s.page.first_child(root).is_none() && !has_named_attr(&s.page, root));
    if skip_leaf || !is_in_main_document(vm, root) {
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

pub(super) fn collect_subtree_names(vm: &Vm, root: NodeId) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if with_state(|s| has_named_attr(&s.page, node)) {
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
        }
        let mut child = first_child_of(vm, node);
        while let Some(c) = child {
            stack.push(c);
            child = next_sibling_of(vm, c);
        }
    }
    names
}

pub(super) fn unregister_named_subtree(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, root: NodeId) {
    let skip_leaf =
        with_state(|s| s.page.first_child(root).is_none() && !has_named_attr(&s.page, root));
    if skip_leaf {
        return;
    }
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

pub(super) fn sync_named_after_attr(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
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
