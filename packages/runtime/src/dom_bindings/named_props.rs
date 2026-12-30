// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document and Window named-property getters, syncing and subtree registration.
//! Window named properties resolve lazily from the id index and a small named-tag cache.

use std::cell::RefCell;

use rustc_hash::{FxHashMap, FxHashSet};
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, with_state};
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
use super::forms::{nearest_form, sync_form_named_getters};

const MAX_EAGER_DOC_NAMED: usize = 512;
const NAMED_WINDOW_TAGS: [&str; 5] = ["embed", "form", "img", "object", "iframe"];
const DOC_NAMED_LIST_KEY: &str = "__ks_doc_named_list";
const DOC_NAMED_PREFIX: &str = "__ks_doc_nm_";

#[derive(Default)]
struct NamedTagNames {
    counts: FxHashMap<String, u32>,
    by_node: FxHashMap<u32, String>,
}

thread_local! {
    static NAMED_ELEMENT_NAMES: RefCell<Option<NamedTagNames>> = const { RefCell::new(None) };
}

fn is_html_node(state: &WaveWindState, node: NodeId) -> bool {
    state.page.namespace(node).is_some_and(|ns| ns.is_html())
}

fn named_tag_name(state: &WaveWindState, node: NodeId) -> Option<String> {
    if !is_html_node(state, node) {
        return None;
    }
    let tag = state.page.local_name(node)?;
    let tag_str: &str = tag.as_ref();
    if !NAMED_WINDOW_TAGS.contains(&tag_str) {
        return None;
    }
    let (_, value) = state
        .page
        .get_attribute(node, &markup5ever::local_name!("name"))?;
    if value.is_empty() {
        return None;
    }
    Some(value.to_owned())
}

fn increment_name(counts: &mut FxHashMap<String, u32>, name: &str) {
    if let Some(count) = counts.get_mut(name) {
        *count += 1;
    } else {
        counts.insert(name.to_owned(), 1);
    }
}

fn decrement_name(counts: &mut FxHashMap<String, u32>, name: &str) {
    let remove = if let Some(count) = counts.get_mut(name) {
        *count = count.saturating_sub(1);
        *count == 0
    } else {
        false
    };
    if remove {
        counts.remove(name);
    }
}

fn update_named_tag_entry(state: &WaveWindState, cache: &mut NamedTagNames, node: NodeId) {
    let current = named_tag_name(state, node);
    let raw = node.raw();
    if cache.by_node.get(&raw) == current.as_ref() {
        return;
    }
    if let Some(old) = cache.by_node.remove(&raw) {
        decrement_name(&mut cache.counts, &old);
    }
    if let Some(name) = current {
        cache.by_node.insert(raw, name.clone());
        increment_name(&mut cache.counts, &name);
    }
}

fn push_children(state: &WaveWindState, node: NodeId, stack: &mut Vec<NodeId>) {
    let mut child = state.page.last_child(node);
    while let Some(current) = child {
        stack.push(current);
        child = state.page.prev_sibling(current);
    }
}

fn push_doc_name(doc_names: &mut Vec<String>, doc_seen: &mut FxHashSet<String>, name: &str) {
    if doc_names.len() >= MAX_EAGER_DOC_NAMED || doc_seen.contains(name) {
        return;
    }
    let owned = name.to_owned();
    doc_seen.insert(owned.clone());
    doc_names.push(owned);
}

fn collect_named_tag_element(
    state: &WaveWindState,
    node: NodeId,
    tag: &str,
    cache: &mut NamedTagNames,
    doc_names: &mut Vec<String>,
    doc_seen: &mut FxHashSet<String>,
) {
    let name = state
        .page
        .get_attribute(node, &markup5ever::local_name!("name"))
        .map(|(_, value)| value)
        .filter(|value| !value.is_empty());
    let has_name = name.is_some();
    if let Some(name) = name {
        cache.by_node.insert(node.raw(), name.to_owned());
        increment_name(&mut cache.counts, name);
        push_doc_name(doc_names, doc_seen, name);
    }
    let wants_id = tag == "object" || (tag == "img" && has_name);
    if !wants_id {
        return;
    }
    let id = state
        .page
        .get_attribute(node, &markup5ever::local_name!("id"))
        .map(|(_, value)| value)
        .filter(|value| !value.is_empty());
    if let Some(id) = id {
        push_doc_name(doc_names, doc_seen, id);
    }
}

fn collect_window_named_tags(
    state: &WaveWindState,
    doc_names: &mut Vec<String>,
    doc_seen: &mut FxHashSet<String>,
) -> NamedTagNames {
    let mut cache = NamedTagNames::default();
    let root = state.page.document_root();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let Some(tag_ref) = state.page.local_name(node) else {
            push_children(state, node, &mut stack);
            continue;
        };
        let tag_str: &str = tag_ref.as_ref();
        if is_html_node(state, node) && NAMED_WINDOW_TAGS.contains(&tag_str) {
            collect_named_tag_element(state, node, tag_str, &mut cache, doc_names, doc_seen);
        }
        push_children(state, node, &mut stack);
    }
    cache
}

fn collect_named_tags_only(state: &WaveWindState) -> NamedTagNames {
    let mut doc_names = Vec::new();
    let mut doc_seen = FxHashSet::default();
    collect_window_named_tags(state, &mut doc_names, &mut doc_seen)
}

fn store_named_tag_names(cache: NamedTagNames) {
    NAMED_ELEMENT_NAMES.with(|slot| *slot.borrow_mut() = Some(cache));
}

impl WaveWindState {
    /// O(1) check for a Window named property, from an `id` or a named tag element.
    pub(crate) fn window_named_exists(&self, name: &str) -> bool {
        if name.is_empty() || name.starts_with("__ks") {
            return false;
        }
        if self.page.get_element_by_id(name).is_some() {
            return true;
        }
        NAMED_ELEMENT_NAMES.with(|slot| {
            let mut slot = slot.borrow_mut();
            let cache = slot.get_or_insert_with(|| collect_named_tags_only(self));
            cache.counts.contains_key(name)
        })
    }

    /// Resolves every element a Window named property reaches, in document order.
    pub(crate) fn window_named_nodes(&self, vm: &Vm, name: &str) -> (Vec<NodeId>, bool) {
        resolve_window_named_nodes(vm, name)
    }

    /// Drops cached named-tag names for a fresh engine or document.
    pub(crate) fn reset_window_named_names(&self) {
        NAMED_ELEMENT_NAMES.with(|slot| *slot.borrow_mut() = None);
    }

    /// Updates the named-tag cache after one element's name attribute changes.
    pub(crate) fn note_named_tag_node(&self, node: NodeId) {
        NAMED_ELEMENT_NAMES.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(cache) = slot.as_mut() else {
                return;
            };
            update_named_tag_entry(self, cache, node);
        });
    }

    /// Drops the named-tag names of a subtree that left the document.
    pub(crate) fn forget_named_subtree(&self, root: NodeId) {
        NAMED_ELEMENT_NAMES.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(cache) = slot.as_mut() else {
                return;
            };
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                if let Some(old) = cache.by_node.remove(&node.raw()) {
                    decrement_name(&mut cache.counts, &old);
                }
                push_children(self, node, &mut stack);
            }
        });
    }
}

fn install_doc_named_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc_val: Value,
    name: &str,
    idx: u16,
) {
    let atom = vm.intern(name);
    let getter = vm.register_magic_native(atom, named_doc_prop_getter, idx);
    let setter = vm.register_magic_native(atom, named_doc_prop_setter, idx);
    let key = intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(getter),
        set: Some(setter),
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = wind::vm::define_own_property(vm, host, doc_val, key, &desc);
}

fn ensure_doc_named_getter(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, doc_val: Value, name: &str) {
    if name.is_empty() {
        return;
    }
    let atom = vm.intern(name);
    if let Some(idx) = named_index_lookup(vm, host, doc_val, DOC_NAMED_PREFIX, name) {
        if wind::vm::has_property(vm, host, doc_val, atom).unwrap_or(false) {
            return;
        }
        install_doc_named_getter(vm, host, doc_val, name, idx);
        return;
    }
    if wind::vm::has_property(vm, host, doc_val, atom).unwrap_or(false) {
        return;
    }
    let Some(idx) = named_index_assign(
        vm,
        host,
        doc_val,
        DOC_NAMED_LIST_KEY,
        DOC_NAMED_PREFIX,
        name,
    ) else {
        return;
    };
    install_doc_named_getter(vm, host, doc_val, name, idx);
}

fn remove_doc_named_getter(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, doc_val: Value, name: &str) {
    if named_index_lookup(vm, host, doc_val, DOC_NAMED_PREFIX, name).is_none() {
        return;
    }
    let atom = vm.intern(name);
    let _ = wind::vm::delete_property(vm, host, doc_val, atom);
}

pub(super) fn named_doc_prop_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let doc_val = wrap_node(vm, with_state(|s| s.page.document_root()));
    let Some(name) = named_list_name_at(vm, host, doc_val, DOC_NAMED_LIST_KEY, magic) else {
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
    if let Some(name) = named_list_name_at(vm, host, doc_val, DOC_NAMED_LIST_KEY, magic) {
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
    if !with_state(|s| is_html_node(s, node)) {
        return;
    }
    let tag = local_name_string(vm, node).unwrap_or_default();
    let has_name = name_attr.is_some();
    if let Some(id) = id
        && (tag == "object" || (tag == "img" && has_name))
    {
        ensure_doc_named_getter(vm, host, doc_val, &id);
    }
    let is_named_tag = NAMED_WINDOW_TAGS.contains(&tag.as_str());
    if is_named_tag && let Some(name) = name_attr {
        ensure_doc_named_getter(vm, host, doc_val, &name);
    }
}

pub(super) fn register_named_subtree(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, root: NodeId) {
    let skip_leaf =
        with_state(|s| s.page.first_child(root).is_none() && !has_named_attr(&s.page, root));
    if skip_leaf || !is_in_main_document(vm, root) {
        return;
    }
    if let Some(form) = nearest_form(vm, root) {
        sync_form_named_getters(vm, host, form);
    }
    let main_root = with_state(|s| s.page.document_root());
    let doc_val = wrap_node(vm, main_root);
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        register_named_node(vm, host, doc_val, node);
        with_state(|s| s.note_named_tag_node(node));
        if local_name_string(vm, node).as_deref() == Some("form") {
            sync_form_named_getters(vm, host, node);
        }
        let mut child = first_child_of(vm, node);
        while let Some(c) = child {
            stack.push(c);
            child = next_sibling_of(vm, c);
        }
    }
}

fn collect_doc_candidate_node(vm: &Vm, node: NodeId, names: &mut Vec<String>) {
    let tag = local_name_string(vm, node).unwrap_or_default();
    let name_attr = attr_string(vm, node, "name").filter(|s| !s.is_empty());
    let has_name = name_attr.is_some();
    if let Some(name) = name_attr
        && NAMED_WINDOW_TAGS.contains(&tag.as_str())
        && !names.contains(&name)
    {
        names.push(name);
    }
    let wants_id = tag == "object" || (tag == "img" && has_name);
    if !wants_id {
        return;
    }
    if let Some(id) = attr_string(vm, node, "id").filter(|s| !s.is_empty())
        && !names.contains(&id)
    {
        names.push(id);
    }
}

fn collect_doc_candidate_names(vm: &Vm, root: NodeId) -> Vec<String> {
    let mut names = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if with_state(|s| is_html_node(s, node) && has_named_attr(&s.page, node)) {
            collect_doc_candidate_node(vm, node, &mut names);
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
    with_state(|s| s.forget_named_subtree(root));
    let names = collect_doc_candidate_names(vm, root);
    if names.is_empty() {
        return;
    }
    let main_root = with_state(|s| s.page.document_root());
    let doc_val = wrap_node(vm, main_root);
    for name in names {
        if named_index_lookup(vm, host, doc_val, DOC_NAMED_PREFIX, &name).is_none() {
            continue;
        }
        if resolve_doc_named_nodes(vm, &name).is_empty() {
            remove_doc_named_getter(vm, host, doc_val, &name);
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
    with_state(|s| s.note_named_tag_node(node));
    if local_name_string(vm, node).as_deref() == Some("form") {
        sync_form_named_getters(vm, host, node);
    } else if let Some(form) = nearest_form(vm, node) {
        sync_form_named_getters(vm, host, form);
    }
}

/// Syncs Document named properties and the Window named-property cache from the current DOM.
/// Call after parsing a page (before running its scripts) to expose ids/names from the first line.
pub fn sync_named_properties(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let main_root = with_state(|s| s.page.document_root());
    let doc_val = wrap_node(vm, main_root);
    let dom_exc = global_value(vm, host, "DOMException");
    ensure_ctor_name(vm, host, dom_exc, "DOMException");
    let mut doc_names: Vec<String> = Vec::new();
    let mut doc_seen: FxHashSet<String> = Default::default();
    let cache = with_state(|s| collect_window_named_tags(s, &mut doc_names, &mut doc_seen));
    store_named_tag_names(cache);
    let old_doc = named_list_names(vm, host, doc_val, DOC_NAMED_LIST_KEY);
    for name in old_doc {
        if !doc_seen.contains(&name) {
            remove_doc_named_getter(vm, host, doc_val, &name);
        }
    }
    for name in &doc_names {
        ensure_doc_named_getter(vm, host, doc_val, name);
    }
    bump_dom_epoch();
    set_internal(vm, host, doc_val, "__ks_named_synced", Value::TRUE);
    let forms = with_state(|s| s.page.get_elements_by_tag_name(main_root, "form"));
    for form in forms {
        sync_form_named_getters(vm, host, form);
    }
    let dirty_atom = vm.intern("__ks_named_dirty");
    let _ = wind::vm::delete_property(vm, host, doc_val, dirty_atom);
}
