// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DocumentFragment and ShadowRoot prototype bindings.

use rustc_hash::FxHashMap;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId, NodeKind, ShadowRootMode, ShadowRootOptions};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, type_error, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement};

use super::element::{element_inner_html_set, is_valid_shadow_host_doc};
use super::element_ops::selector_error;
use super::helpers::{
    arg, arg_str, attr_bool, attr_string, bool_of, element_children_of, first_child_of,
    get_internal, get_prop, global_value, node_kind, node_list_value, parent_of, set_internal,
    str_of, str_value, this_node, wrap_node, wrap_opt,
};
use super::mutation::{args_to_nodes, dom_insert_before, dom_remove_child, remove_all_children};

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Options carried for a shadow root outside the wave-dom metadata.
#[derive(Clone, Copy, Default)]
pub(super) struct ShadowMeta {
    pub(super) delegates_focus: bool,
    pub(super) serializable: bool,
    pub(super) clonable: bool,
    pub(super) manual_slots: bool,
    pub(super) imperative: bool,
}

impl ShadowMeta {
    fn from_options(options: ShadowRootOptions) -> Self {
        Self {
            delegates_focus: options.delegates_focus,
            serializable: options.serializable,
            clonable: options.clonable,
            manual_slots: false,
            imperative: false,
        }
    }
}

fn meta_on_wrapper(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> Option<ShadowMeta> {
    let value = wrap_node(vm, node);
    get_internal(vm, host, value, "__ks_sr_meta")?;
    let flag = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str| {
        get_internal(vm, host, value, name).is_some_and(|v| bool_of(vm, v))
    };
    Some(ShadowMeta {
        delegates_focus: flag(vm, host, "__ks_sr_delegates"),
        serializable: flag(vm, host, "__ks_sr_serializable"),
        clonable: flag(vm, host, "__ks_sr_clonable"),
        manual_slots: flag(vm, host, "__ks_sr_manual"),
        imperative: flag(vm, host, "__ks_sr_imperative"),
    })
}

fn write_meta_on_wrapper(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    meta: ShadowMeta,
) {
    let value = wrap_node(vm, node);
    let boolean = |on: bool| if on { Value::TRUE } else { Value::FALSE };
    set_internal(vm, host, value, "__ks_sr_meta", Value::TRUE);
    set_internal(
        vm,
        host,
        value,
        "__ks_sr_delegates",
        boolean(meta.delegates_focus),
    );
    set_internal(
        vm,
        host,
        value,
        "__ks_sr_serializable",
        boolean(meta.serializable),
    );
    set_internal(vm, host, value, "__ks_sr_clonable", boolean(meta.clonable));
    set_internal(
        vm,
        host,
        value,
        "__ks_sr_manual",
        boolean(meta.manual_slots),
    );
    set_internal(
        vm,
        host,
        value,
        "__ks_sr_imperative",
        boolean(meta.imperative),
    );
    set_internal(
        vm,
        host,
        value,
        "__ks_clonableShadow",
        boolean(meta.clonable),
    );
}

/// Stores shadow root options on both the host and shadow root wrappers.
pub(super) fn write_shadow_meta(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    host_node: NodeId,
    root_node: NodeId,
    meta: ShadowMeta,
) {
    write_meta_on_wrapper(vm, host, root_node, meta);
    if host_node != root_node {
        write_meta_on_wrapper(vm, host, host_node, meta);
    }
}

/// Reads shadow root options, falling back to the parser-recorded options.
pub(super) fn read_shadow_meta(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root_node: NodeId,
) -> ShadowMeta {
    let (host_node, options) = with_state(|s| match s.page.doc.shadow_root_data(root_node) {
        Some(data) => (Some(data.host), Some(data.options)),
        None => (None, None),
    });
    if let Some(meta) = meta_on_wrapper(vm, host, root_node) {
        return meta;
    }
    if let Some(host_node) = host_node
        && let Some(meta) = meta_on_wrapper(vm, host, host_node)
    {
        return meta;
    }
    ShadowMeta::from_options(options.unwrap_or_default())
}

pub(super) fn fragment_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let children = element_children_of(vm, node);
    Ok(node_list_value(vm, host, children, true))
}
pub(super) fn fragment_child_element_count(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let count = element_children_of(vm, node).len();
    Ok(Value::from_u32(count as u32))
}
pub(super) fn fragment_first_element_child(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let child = with_state(|s| s.page.first_element_child(node));
    Ok(wrap_opt(vm, child))
}
pub(super) fn fragment_last_element_child(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let child = with_state(|s| s.page.last_element_child(node));
    Ok(wrap_opt(vm, child))
}
pub(super) fn fragment_query_selector(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found = with_state_mut(|s| s.page.query_selector(node, &selector))
        .map_err(|msg| selector_error(vm, host, msg))?;
    Ok(wrap_opt(vm, found))
}
pub(super) fn fragment_query_selector_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found = with_state_mut(|s| s.page.query_selector_all(node, &selector))
        .map_err(|msg| selector_error(vm, host, msg))?;
    Ok(node_list_value(vm, host, found, false))
}
pub(super) fn fragment_get_element_by_id(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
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
pub(super) fn fragment_get_elements_by_tag_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let tag = arg_str(vm, host, args, 0);
    let found = with_state(|s| s.page.get_elements_by_tag_name(node, &tag));
    Ok(node_list_value(vm, host, found, true))
}
pub(super) fn fragment_get_elements_by_class_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let names = arg_str(vm, host, args, 0);
    let found = with_state(|s| s.page.get_elements_by_class_name(node, &names));
    Ok(node_list_value(vm, host, found, true))
}
pub(super) fn fragment_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    for child in nodes {
        dom_insert_before(vm, host, node, child, None)?;
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn fragment_prepend(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    let reference = first_child_of(vm, node);
    for child in nodes {
        dom_insert_before(vm, host, node, child, reference)?;
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn fragment_replace_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    remove_all_children(vm, host, node);
    let nodes = args_to_nodes(vm, host, args)?;
    for child in nodes {
        dom_insert_before(vm, host, node, child, None)?;
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn fragment_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_document_fragment());
    Ok(wrap_node(vm, node))
}

fn require_shadow_root(vm: &Vm, this: Value) -> Result<NodeId, JsError> {
    let node = this_node(vm, this)?;
    if with_state(|s| s.page.doc.shadow_root_data(node).is_some()) {
        Ok(node)
    } else {
        Err(type_error("Illegal invocation"))
    }
}

pub(super) fn shadow_root_mode(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = require_shadow_root(vm, this)?;
    let mode = with_state(|s| s.page.doc.shadow_root_data(node).map(|data| data.mode));
    let text = match mode {
        Some(ShadowRootMode::Closed) => "closed",
        _ => "open",
    };
    Ok(str_value(vm, text))
}

pub(super) fn shadow_root_delegates_focus(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = require_shadow_root(vm, this)?;
    let meta = read_shadow_meta(vm, host, node);
    Ok(if meta.delegates_focus {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn shadow_root_serializable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = require_shadow_root(vm, this)?;
    let meta = read_shadow_meta(vm, host, node);
    Ok(if meta.serializable {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn shadow_root_clonable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = require_shadow_root(vm, this)?;
    let meta = read_shadow_meta(vm, host, node);
    Ok(if meta.clonable {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn shadow_root_slot_assignment(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = require_shadow_root(vm, this)?;
    let meta = read_shadow_meta(vm, host, node);
    Ok(str_value(
        vm,
        if meta.manual_slots { "manual" } else { "named" },
    ))
}

pub(super) fn shadow_root_host(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = require_shadow_root(vm, this)?;
    let host = with_state(|s| s.page.doc.shadow_root_data(node).map(|data| data.host));
    Ok(wrap_opt(vm, host))
}

pub(super) fn shadow_root_get_html(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = require_shadow_root(vm, this)?;
    get_html_impl(vm, host, node, args)
}

pub(super) fn shadow_root_set_html_unsafe(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = require_shadow_root(vm, this)?;
    let html = str_of(vm, host, arg(args, 0));
    set_html_unsafe_impl(vm, host, this, node, &html)?;
    Ok(Value::UNDEFINED)
}

/// Parses `html` into an element or shadow root and attaches declarative shadow roots.
pub(super) fn set_html_unsafe_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
    html: &str,
) -> Result<(), JsError> {
    let html_value = str_value(vm, html);
    element_inner_html_set(vm, host, this, &[html_value])?;
    let target = with_state(|s| {
        let is_template = s.page.namespace(node).is_some_and(|ns| ns.is_html())
            && s.page
                .local_name(node)
                .is_some_and(|name| name == "template");
        if is_template {
            s.page.doc.template_contents(node).unwrap_or(node)
        } else {
            node
        }
    });
    apply_declarative_shadow_roots(vm, host, target);
    mark_subtree_scripts_started(target);
    upgrade_custom_elements(vm, host, target);
    Ok(())
}

fn shadow_mode_from_value(value: &str) -> Option<ShadowRootMode> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("open") {
        Some(ShadowRootMode::Open)
    } else if value.eq_ignore_ascii_case("closed") {
        Some(ShadowRootMode::Closed)
    } else {
        None
    }
}

fn is_html_template(page: &crate::traits::WavePage, node: NodeId) -> bool {
    page.namespace(node).is_some_and(|ns| ns.is_html())
        && page.local_name(node).is_some_and(|name| name == "template")
}

fn move_template_contents_into_shadow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    template: NodeId,
    root: NodeId,
    contents: Option<NodeId>,
) {
    let Some(contents) = contents else {
        return;
    };
    let children = with_state(|s| s.page.doc.children(contents));
    for child in children {
        let _ = dom_insert_before(vm, host, root, child, None);
    }
    with_state_mut(|s| s.page.doc.set_template_contents(template, None));
    with_state_mut(|s| s.page.doc.remove_node(contents));
}

/// Converts `<template shadowrootmode>` nodes into attached shadow roots.
pub(super) fn apply_declarative_shadow_roots(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    container: NodeId,
) {
    let mut stack = vec![container];
    while let Some(current) = stack.pop() {
        let is_template = with_state(|s| is_html_template(&s.page, current));
        if is_template
            && let Some(mode_attr) = attr_string(vm, current, "shadowrootmode")
            && let Some(mode) = shadow_mode_from_value(&mode_attr)
            && let Some(parent) = parent_of(vm, current)
            && node_kind(vm, parent) == Some(NodeKind::Element)
        {
            let can_attach = with_state(|s| {
                is_valid_shadow_host_doc(&s.page.doc, parent)
                    && s.page.doc.attached_shadow_root_id(parent).is_none()
            });
            if can_attach {
                let delegates_focus = attr_bool(vm, current, "shadowrootdelegatesfocus");
                let serializable = attr_bool(vm, current, "shadowrootserializable");
                let clonable = attr_bool(vm, current, "shadowrootclonable");
                let manual_slots = attr_string(vm, current, "shadowrootslotassignment")
                    .is_some_and(|value| value.trim().eq_ignore_ascii_case("manual"));
                let contents = with_state(|s| s.page.doc.template_contents(current));
                let root = with_state_mut(|s| s.page.doc.attach_shadow(parent, mode));
                if let Some(root) = root {
                    write_shadow_meta(
                        vm,
                        host,
                        parent,
                        root,
                        ShadowMeta {
                            delegates_focus,
                            serializable,
                            clonable,
                            manual_slots,
                            imperative: false,
                        },
                    );
                    move_template_contents_into_shadow(vm, host, current, root, contents);
                    let _ = dom_remove_child(vm, host, parent, current);
                    stack.push(root);
                    continue;
                }
            }
        }
        let next_parent = with_state(|s| {
            if is_template {
                s.page.doc.template_contents(current).unwrap_or(current)
            } else {
                current
            }
        });
        let children = with_state(|s| s.page.doc.children(next_parent));
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
}

fn upgrade_custom_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, root: NodeId) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let (tag, children, template_contents, shadow_root) = with_state(|s| {
            (
                s.page.local_name(node).map(|name| name.to_string()),
                s.page.doc.children(node),
                s.page.doc.template_contents(node),
                s.page.doc.attached_shadow_root_id(node),
            )
        });
        if let Some(tag) = tag {
            crate::web_apis::maybe_upgrade_custom_element(vm, host, node, &tag);
        }
        stack.extend(children);
        if let Some(contents) = template_contents {
            stack.push(contents);
        }
        if let Some(shadow) = shadow_root {
            stack.push(shadow);
        }
    }
}

pub(crate) fn mark_subtree_scripts_started(root: NodeId) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let (is_script, template_contents, shadow_root, children) = with_state(|s| {
            let is_script = s.page.namespace(node).is_some_and(|ns| ns.is_html())
                && s.page.local_name(node).is_some_and(|name| name == "script");
            let template_contents = s.page.doc.template_contents(node);
            let shadow_root = s.page.doc.attached_shadow_root_id(node);
            let children = s.page.doc.children(node);
            (is_script, template_contents, shadow_root, children)
        });
        if is_script {
            crate::mark_script_started(node);
        }
        stack.extend(children);
        if let Some(contents) = template_contents {
            stack.push(contents);
        }
        if let Some(shadow) = shadow_root {
            stack.push(shadow);
        }
    }
}

fn sequence_from_iterable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<Value>, JsError> {
    if !value.is_object() && !wind::vm::is_callable(vm, value) {
        return Err(type_error(
            "Failed to execute 'getHTML': The provided value cannot be converted to a sequence.",
        ));
    }
    let symbol_ctor = global_value(vm, host, "Symbol");
    if !symbol_ctor.is_object() {
        return Err(type_error(
            "Failed to execute 'getHTML': The provided value cannot be converted to a sequence.",
        ));
    }
    let iter_key = get_prop(vm, host, symbol_ctor, "iterator")?;
    let iter_fn = wind::vm::get_element(vm, host, value, iter_key)?;
    if !wind::vm::is_callable(vm, iter_fn) {
        return Err(type_error(
            "Failed to execute 'getHTML': The provided value cannot be converted to a sequence.",
        ));
    }
    let iterator = vm.call_value(iter_fn, value, &[], host)?;
    if !iterator.is_object() {
        return Err(type_error("Iterator result is not an object."));
    }
    let next_fn = get_prop(vm, host, iterator, "next")?;
    if !wind::vm::is_callable(vm, next_fn) {
        return Err(type_error("Iterator next is not callable."));
    }
    let mut out = Vec::new();
    loop {
        let step = vm.call_value(next_fn, iterator, &[], host)?;
        if !step.is_object() {
            return Err(type_error("Iterator result is not an object."));
        }
        let done = get_prop(vm, host, step, "done")?;
        if bool_of(vm, done) {
            break;
        }
        out.push(get_prop(vm, host, step, "value")?);
    }
    Ok(out)
}

/// Shared `getHTML(options?)` implementation for elements and shadow roots.
pub(super) fn get_html_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    args: &[Value],
) -> Result<Value, JsError> {
    let options = arg(args, 0);
    let mut serializable = false;
    let mut listed: Vec<NodeId> = Vec::new();
    let mut seen: FxHashMap<NodeId, ()> = FxHashMap::default();
    if !options.is_undefined() && !options.is_null() {
        if !options.is_object() && !wind::vm::is_callable(vm, options) {
            return Err(type_error(
                "Failed to execute 'getHTML': The provided value is not of type 'GetHTMLOptions'.",
            ));
        }
        let serializable_value = get_prop(vm, host, options, "serializableShadowRoots")?;
        serializable = bool_of(vm, serializable_value);
        let roots_value = get_prop(vm, host, options, "shadowRoots")?;
        if !roots_value.is_undefined() {
            for item in sequence_from_iterable(vm, host, roots_value)? {
                let Some(root) = WaveWindState::unwrap_node(vm, item) else {
                    return Err(type_error(
                        "Failed to execute 'getHTML': Failed to convert value to 'ShadowRoot'.",
                    ));
                };
                if node_kind(vm, root) != Some(NodeKind::ShadowRoot) {
                    return Err(type_error(
                        "Failed to execute 'getHTML': Failed to convert value to 'ShadowRoot'.",
                    ));
                }
                if seen.insert(root, ()).is_none() {
                    listed.push(root);
                }
            }
        }
    }
    let target = with_state(|s| {
        if is_html_template(&s.page, node) {
            s.page.doc.template_contents(node).unwrap_or(node)
        } else {
            node
        }
    });
    let mut roots: FxHashMap<NodeId, ShadowMeta> = FxHashMap::default();
    for root in listed {
        roots.insert(root, read_shadow_meta(vm, host, root));
    }
    if serializable {
        let found = with_state(|s| collect_serializable_root_ids(&s.page.doc, target));
        for root in found {
            if roots.contains_key(&root) {
                continue;
            }
            let meta = read_shadow_meta(vm, host, root);
            if meta.serializable {
                roots.insert(root, meta);
            }
        }
    }
    let html = if roots.is_empty() {
        with_state(|s| s.page.inner_html(target))
    } else {
        with_state(|s| serialize_get_html(&s.page.doc, target, &roots))
    };
    Ok(str_value(vm, &html))
}

fn collect_serializable_root_ids(doc: &Document, target: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    if doc.element(target).is_some() {
        collect_shadow_roots_from_node(doc, target, &mut out);
    } else {
        collect_shadow_roots_from_children(doc, target, &mut out);
    }
    out
}

fn collect_shadow_roots_from_children(doc: &Document, container: NodeId, out: &mut Vec<NodeId>) {
    for child in doc.children(container) {
        collect_shadow_roots_from_node(doc, child, out);
    }
}

fn collect_shadow_roots_from_node(doc: &Document, node: NodeId, out: &mut Vec<NodeId>) {
    let Some(el) = doc.element(node) else {
        return;
    };
    if let Some(root) = doc.attached_shadow_root_id(node) {
        out.push(root);
        collect_shadow_roots_from_children(doc, root, out);
    }
    let is_template = el.ns().is_html() && {
        let name: &str = doc.tag_name(el).as_ref();
        name == "template"
    };
    if is_template {
        if let Some(contents) = doc.template_contents(node) {
            collect_shadow_roots_from_children(doc, contents, out);
        } else {
            collect_shadow_roots_from_children(doc, node, out);
        }
    } else {
        collect_shadow_roots_from_children(doc, node, out);
    }
}

enum SerWork {
    Node(NodeId),
    Close(NodeId),
    Shadow(NodeId, ShadowMeta),
    Raw(&'static str),
}
fn push_child_nodes(doc: &Document, container: NodeId, stack: &mut Vec<SerWork>) {
    for child in doc.children(container).into_iter().rev() {
        stack.push(SerWork::Node(child));
    }
}
fn serialize_get_html(
    doc: &Document,
    target: NodeId,
    roots: &FxHashMap<NodeId, ShadowMeta>,
) -> String {
    let mut out = String::new();
    if doc.links(target).is_none() {
        return out;
    }
    let mut stack = Vec::new();
    if doc.element(target).is_some() {
        push_serialized_children(doc, target, roots, &mut stack);
    } else {
        push_child_nodes(doc, target, &mut stack);
    }
    while let Some(work) = stack.pop() {
        match work {
            SerWork::Raw(text) => out.push_str(text),
            SerWork::Close(node) => {
                if let Some(el) = doc.element(node) {
                    out.push_str("</");
                    write_element_close_name(doc, el, doc.is_xml(), &mut out);
                    out.push('>');
                }
            }
            SerWork::Shadow(root, meta) => {
                write_shadow_root_template(doc, root, meta, &mut out);
                stack.push(SerWork::Raw("</template>"));
                push_child_nodes(doc, root, &mut stack);
            }
            SerWork::Node(node) => write_serialized_node(doc, node, roots, &mut out, &mut stack),
        }
    }
    out
}

fn push_serialized_children(
    doc: &Document,
    node: NodeId,
    roots: &FxHashMap<NodeId, ShadowMeta>,
    stack: &mut Vec<SerWork>,
) {
    let Some(el) = doc.element(node) else {
        push_child_nodes(doc, node, stack);
        return;
    };
    let name: &str = doc.tag_name(el).as_ref();
    let child_parent = if el.ns().is_html() && name == "template" {
        el.template_contents().unwrap_or(node)
    } else {
        node
    };
    push_child_nodes(doc, child_parent, stack);
    if let Some(root) = doc.attached_shadow_root_id(node)
        && let Some(meta) = roots.get(&root)
    {
        stack.push(SerWork::Shadow(root, *meta));
    }
}

fn write_serialized_node(
    doc: &Document,
    node: NodeId,
    roots: &FxHashMap<NodeId, ShadowMeta>,
    out: &mut String,
    stack: &mut Vec<SerWork>,
) {
    let Some(kind) = doc.links(node).map(|links| links.kind) else {
        return;
    };
    match kind {
        NodeKind::Element => write_serialized_element(doc, node, roots, out, stack),
        NodeKind::Text => {
            let text = doc.text(node).unwrap_or("");
            if text_parent_is_raw(doc, node) {
                out.push_str(text);
            } else {
                push_escaped_html::<false>(out, text);
            }
        }
        NodeKind::Comment => {
            out.push_str("<!--");
            out.push_str(doc.text(node).unwrap_or(""));
            out.push_str("-->");
        }
        NodeKind::ProcessingInstruction => {
            if let Some(info) = doc.pi_info(node) {
                out.push_str("<?");
                out.push_str(&info.target);
                if !info.data.is_empty() {
                    out.push(' ');
                    out.push_str(&info.data);
                }
                out.push_str("?>");
            }
        }
        NodeKind::Document | NodeKind::ShadowRoot => {
            push_child_nodes(doc, node, stack);
        }
        NodeKind::DocumentType => {
            if doc.is_xml()
                && let Some(info) = doc.doctype_info(node)
            {
                out.push_str("<!DOCTYPE ");
                out.push_str(&info.name);
                if !info.public_id.is_empty() {
                    out.push_str(" PUBLIC \"");
                    out.push_str(&info.public_id);
                    out.push('"');
                    if !info.system_id.is_empty() {
                        out.push_str(" \"");
                        out.push_str(&info.system_id);
                        out.push('"');
                    }
                } else if !info.system_id.is_empty() {
                    out.push_str(" SYSTEM \"");
                    out.push_str(&info.system_id);
                    out.push('"');
                }
                out.push('>');
            }
        }
    }
}

fn write_serialized_element(
    doc: &Document,
    node: NodeId,
    roots: &FxHashMap<NodeId, ShadowMeta>,
    out: &mut String,
    stack: &mut Vec<SerWork>,
) {
    let Some(el) = doc.element(node) else {
        return;
    };
    out.push('<');
    write_qualified_element_name(doc, el, out);
    let pool = doc.attr_pool();
    let strings = doc.strings();
    for (rel, attr) in el.attrs(pool).iter().enumerate() {
        let slot = el.attr_start + rel as u32;
        let stored = pool
            .prefix(slot)
            .map(|p| p.as_ref())
            .filter(|p: &&str| !p.is_empty());
        let prefix = stored.or_else(|| canonical_attr_prefix(attr.name.ns()));
        out.push(' ');
        if let Some(prefix) = prefix {
            out.push_str(prefix);
            out.push(':');
        }
        out.push_str(pool.names.name(attr.name));
        out.push_str("=\"");
        push_escaped_html::<true>(out, strings.get(attr.value));
        out.push('"');
    }
    out.push('>');
    if is_void_element(doc, el) {
        return;
    }
    stack.push(SerWork::Close(node));
    push_serialized_children(doc, node, roots, stack);
}

fn write_qualified_element_name(
    doc: &Document,
    el: &wave_dom::element::ElementData,
    out: &mut String,
) {
    if let Some(prefix) = el
        .prefix()
        .map(|p| p.as_ref())
        .filter(|p: &&str| !p.is_empty())
    {
        out.push_str(prefix);
        out.push(':');
    }
    out.push_str(doc.tag_name(el));
}

fn write_element_close_name(
    doc: &Document,
    el: &wave_dom::element::ElementData,
    xml: bool,
    out: &mut String,
) {
    if xml {
        write_qualified_element_name(doc, el, out);
    } else {
        out.push_str(doc.tag_name(el));
    }
}

fn write_shadow_root_template(doc: &Document, root: NodeId, meta: ShadowMeta, out: &mut String) {
    let mode = doc
        .shadow_root_data(root)
        .map(|data| data.mode)
        .unwrap_or(ShadowRootMode::Open);
    out.push_str("<template shadowrootmode=\"");
    out.push_str(if mode == ShadowRootMode::Closed {
        "closed"
    } else {
        "open"
    });
    out.push('"');
    if meta.delegates_focus {
        out.push_str(" shadowrootdelegatesfocus=\"\"");
    }
    if meta.serializable {
        out.push_str(" shadowrootserializable=\"\"");
    }
    if meta.manual_slots {
        out.push_str(" shadowrootslotassignment=\"manual\"");
    }
    if meta.clonable {
        out.push_str(" shadowrootclonable=\"\"");
    }
    out.push('>');
}

fn canonical_attr_prefix(ns: NamespaceId) -> Option<&'static str> {
    match ns {
        NamespaceId::XLink => Some("xlink"),
        NamespaceId::Xml => Some("xml"),
        NamespaceId::Xmlns => Some("xmlns"),
        _ => None,
    }
}

fn is_void_element(doc: &Document, el: &wave_dom::element::ElementData) -> bool {
    let name: &str = doc.tag_name(el).as_ref();
    el.ns().is_html() && VOID_ELEMENTS.contains(&name)
}

fn text_parent_is_raw(doc: &Document, node: NodeId) -> bool {
    let Some(parent) = doc.links(node).and_then(|links| links.parent) else {
        return false;
    };
    let Some(el) = doc.element(parent) else {
        return false;
    };
    if !el.ns().is_html() {
        return false;
    }
    let name: &str = doc.tag_name(el).as_ref();
    matches!(
        name,
        "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext"
    ) || (doc.scripting() && name == "noscript")
}

fn push_escaped_html<const ESCAPE_QUOTES: bool>(out: &mut String, text: &str) {
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        let entity = match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' if ESCAPE_QUOTES => "&quot;",
            '\u{00A0}' => "&nbsp;",
            _ => continue,
        };
        out.push_str(&text[start..index]);
        out.push_str(entity);
        start = index + ch.len_utf8();
    }
    out.push_str(&text[start..]);
}
