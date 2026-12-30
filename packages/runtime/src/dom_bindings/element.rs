// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element prototype core getters, class list, shadow DOM and animation bindings.

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{NodeId, NodeKind, ShadowRootMode};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, make_js_array, type_error, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement};

use super::collections::{bump_dom_epoch, is_in_main_document};
use super::document_fragments::{ShadowMeta, read_shadow_meta, write_shadow_meta};
use super::element_attrs::{
    element_get_attribute_node, element_remove_attribute, element_set_attribute, namespace_uri_for,
};
use super::element_ops::element_bounding_rect;
use super::form_elements::enum_attr_pair;
use super::helpers::{
    arg, arg_bool, attr_bool, attr_reflect_get, attr_string, element_children_of, ext_class_list,
    ext_notify_child_list, get_prop, get_prop_bool, global_proto, make_plain_object_with_proto,
    next_element_sibling_of, node_children, node_kind, node_list_value, prev_element_sibling_of,
    resolved_promise, set_attr_raw, set_bool_attr, set_internal, set_prop, str_of, str_value,
    this_node, throw_dom_exception, try_str_of, wrap_node, wrap_opt,
};
use super::macros::{attr_string_getter, attr_string_setter, bool_attr_getter, bool_attr_setter};
use super::mutation::{on_subtree_connected, remove_all_children};
use super::named_props::{register_named_subtree, sync_named_after_attr, unregister_named_subtree};

pub(super) fn element_tag_name(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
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

pub(super) fn element_local_name(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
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

pub(super) fn element_namespace_uri(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns = with_state(|s| s.page.doc.element_namespace(node));
    let value = match ns {
        Some(ns) if ns.is_empty() => Value::NULL,
        Some(ns) => str_value(vm, ns.as_ref()),
        None => Value::NULL,
    };
    Ok(value)
}

pub(super) fn element_prefix(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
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

pub(super) fn element_attributes(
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
            for (rel, attr) in list.iter().enumerate() {
                let slot = el.attr_start + rel as u32;
                let prefix = pool
                    .prefix(slot)
                    .map(|p| p.to_string())
                    .filter(|p| !p.is_empty());
                let local = pool.names.name(attr.name);
                let name = match &prefix {
                    Some(prefix) => format!("{prefix}:{local}"),
                    None => local.to_string(),
                };
                let ns_uri = match attr.name.ns() {
                    NamespaceId::Custom => pool.custom_attr_ns(slot).map(|n| n.to_string()),
                    other => namespace_uri_for(other),
                };
                out.push((
                    name,
                    strings.get(attr.value).to_owned(),
                    local.to_string(),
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

pub(super) fn element_inner_html(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let html = with_state(|s| s.page.inner_html(node));
    Ok(str_value(vm, &html))
}

pub(super) fn element_inner_html_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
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

pub(super) fn element_outer_html(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let html = with_state(|s| s.page.outer_html(node));
    Ok(str_value(vm, &html))
}

pub(super) fn element_class_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(ext_class_list(vm, host, node))
}

pub(super) fn element_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let children = element_children_of(vm, node);
    Ok(node_list_value(vm, host, children, true))
}

pub(super) fn element_child_element_count(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let count = element_children_of(vm, node).len();
    Ok(Value::from_u32(count as u32))
}

pub(super) fn element_first_element_child(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let child = with_state(|s| s.page.first_element_child(node));
    Ok(wrap_opt(vm, child))
}

pub(super) fn element_last_element_child(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let child = with_state(|s| s.page.last_element_child(node));
    Ok(wrap_opt(vm, child))
}

pub(super) fn element_next_element_sibling(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, next_element_sibling_of(vm, node)))
}

pub(super) fn element_prev_element_sibling(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, prev_element_sibling_of(vm, node)))
}

attr_string_getter!(element_id_get, "id");
attr_string_setter!(element_id_set, "id");
attr_string_getter!(element_class_name_get, "class");
attr_string_setter!(element_class_name_set, "class");

pub(super) fn element_assigned_slot(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let slot = with_state_mut(|s| {
        s.page.doc.flush_slot_assignments();
        let slot = s.page.doc.assigned_slot(node)?;
        let root = s.page.doc.containing_shadow_root_id(slot)?;
        let open = s
            .page
            .doc
            .shadow_root_data(root)
            .is_some_and(|data| data.mode == wave_dom::ShadowRootMode::Open);
        open.then_some(slot)
    });
    Ok(wrap_opt(vm, slot))
}
pub(super) fn element_request_fullscreen(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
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
pub(super) fn element_request_pointer_lock(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let doc_root = with_state_mut(|s| {
        s.pointer_lock_element = Some(node);
        s.page.document_root()
    });
    let doc_val = wrap_node(vm, doc_root);
    set_internal(vm, host, doc_val, "__ks_pointer_lock_element", this);
    super::document::dispatch_pointer_lock_change(vm, host);
    Ok(resolved_promise(vm, host, Value::UNDEFINED))
}

pub(super) fn element_check_visibility(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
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
    Ok(if w > 0.0 || h > 0.0 {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn element_animate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    super::document_nodes::animate_element(vm, host, node, arg(args, 0), arg(args, 1))
}

pub(super) fn element_get_animations(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let subtree = arg(args, 0).is_object() && get_prop_bool(vm, host, arg(args, 0), "subtree");
    super::document_nodes::element_animations(vm, host, node, subtree)
}

pub(super) fn element_attach_shadow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if node_kind(vm, node) != Some(NodeKind::Element) {
        return Err(type_error("Illegal invocation"));
    }
    let init = arg(args, 0);
    if !init.is_object() {
        return Err(type_error(
            "Failed to execute 'attachShadow' on 'Element': init must be an object",
        ));
    }
    let mode_value = get_prop(vm, host, init, "mode")?;
    let mode_text = if mode_value.is_nullish() {
        String::new()
    } else {
        try_str_of(vm, host, mode_value)?
    };
    let shadow_mode = match mode_text.as_str() {
        "open" => ShadowRootMode::Open,
        "closed" => ShadowRootMode::Closed,
        _ => {
            return Err(type_error(
                "Failed to execute 'attachShadow' on 'Element': mode must be 'open' or 'closed'",
            ));
        }
    };
    let delegates_focus = get_prop_bool(vm, host, init, "delegatesFocus");
    let clonable = get_prop_bool(vm, host, init, "clonable");
    let serializable = get_prop_bool(vm, host, init, "serializable");
    let slot_value = get_prop(vm, host, init, "slotAssignment")?;
    let slot_text = if slot_value.is_undefined() {
        "named".to_owned()
    } else {
        try_str_of(vm, host, slot_value)?
    };
    let manual_slots = match slot_text.as_str() {
        "named" => false,
        "manual" => true,
        _ => {
            return Err(type_error(
                "Failed to execute 'attachShadow' on 'Element': slotAssignment must be 'named' or 'manual'",
            ));
        }
    };
    let valid_host = with_state(|s| is_valid_shadow_host_doc(&s.page.doc, node));
    if !valid_host {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "Failed to execute 'attachShadow' on 'Element': This element does not support attachShadow",
        ));
    }
    if custom_element_disables_shadow(vm, host, node) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "Failed to execute 'attachShadow' on 'Element': Shadow root is disabled for this custom element",
        ));
    }
    if let Some(existing) = with_state(|s| s.page.doc.attached_shadow_root_id(node)) {
        let meta = read_shadow_meta(vm, host, existing);
        let existing_mode =
            with_state(|s| s.page.doc.shadow_root_data(existing).map(|data| data.mode));
        if !meta.imperative && existing_mode == Some(shadow_mode) {
            remove_all_children(vm, host, existing);
            write_shadow_meta(
                vm,
                host,
                node,
                existing,
                ShadowMeta {
                    imperative: true,
                    ..meta
                },
            );
            return Ok(wrap_node(vm, existing));
        }
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "Shadow root cannot be created on a host which already hosts a shadow root",
        ));
    }
    let root = with_state_mut(|s| s.page.doc.attach_shadow(node, shadow_mode));
    let Some(root) = root else {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "Unable to attach a shadow root here",
        ));
    };
    write_shadow_meta(
        vm,
        host,
        node,
        root,
        ShadowMeta {
            delegates_focus,
            serializable,
            clonable,
            manual_slots,
            imperative: true,
        },
    );
    Ok(wrap_node(vm, root))
}

fn custom_element_disables_shadow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> bool {
    let names = with_state(|s| {
        let Some(el) = s.page.doc.element(node) else {
            return Vec::new();
        };
        let local = s.page.doc.tag_name(el).to_string();
        let is_name = el.is_value().map(str::to_owned).or_else(|| {
            s.page
                .get_attribute(node, &LocalName::from("is"))
                .map(|(_, value)| value.to_owned())
        });
        let mut names = Vec::new();
        if local.contains('-') {
            names.push(local.clone());
        }
        if let Some(is_name) = is_name.filter(|name| !name.is_empty() && *name != local) {
            names.push(is_name);
        }
        names
    });
    for tag in names {
        let Some(ctor) = with_state(|s| s.custom_elements.get(&tag).copied()) else {
            continue;
        };
        let Ok(features) = get_prop(vm, host, ctor, "disabledFeatures") else {
            continue;
        };
        if !features.is_object() {
            continue;
        }
        let length = get_prop(vm, host, features, "length")
            .ok()
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 64.0) as usize;
        for index in 0..length {
            let Ok(item) = get_prop(vm, host, features, &index.to_string()) else {
                continue;
            };
            if str_of(vm, host, item) == "shadow" {
                return true;
            }
        }
    }
    false
}

pub(super) fn is_valid_shadow_host_doc(doc: &wave_dom::Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    if !el.ns().is_html() {
        return false;
    }
    let name: &str = doc.tag_name(el).as_ref();
    SHADOW_HOST_SAFELIST.contains(&name) || is_valid_custom_element_name(name)
}

const SHADOW_HOST_SAFELIST: &[&str] = &[
    "article",
    "aside",
    "blockquote",
    "body",
    "div",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "main",
    "nav",
    "p",
    "section",
    "span",
];

const FORBIDDEN_CUSTOM_ELEMENT_NAMES: &[&str] = &[
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

fn is_valid_custom_element_name(name: &str) -> bool {
    if name.len() < 2 || FORBIDDEN_CUSTOM_ELEMENT_NAMES.contains(&name) {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let mut has_hyphen = false;
    for ch in chars {
        if ch == '-' {
            has_hyphen = true;
        } else if ch.is_ascii_uppercase()
            || ch == '\0'
            || matches!(ch, '\t' | '\n' | '\x0C' | '\r' | ' ' | '/' | '>')
        {
            return false;
        }
    }
    has_hyphen
}

const SHADOW_ROOT_MODE_KEYWORDS: &[&str] = &["open", "closed"];
const SHADOW_SLOT_ASSIGNMENT_KEYWORDS: &[&str] = &["named", "manual"];

enum_attr_pair!(
    template_shadow_root_mode_get,
    template_shadow_root_mode_set,
    "shadowrootmode",
    SHADOW_ROOT_MODE_KEYWORDS,
    "",
    ""
);
enum_attr_pair!(
    template_shadow_slot_assignment_get,
    template_shadow_slot_assignment_set,
    "shadowrootslotassignment",
    SHADOW_SLOT_ASSIGNMENT_KEYWORDS,
    "named",
    "named"
);
bool_attr_getter!(
    template_shadow_delegates_focus_get,
    "shadowrootdelegatesfocus"
);
bool_attr_setter!(
    template_shadow_delegates_focus_set,
    "shadowrootdelegatesfocus"
);
bool_attr_getter!(template_shadow_serializable_get, "shadowrootserializable");
bool_attr_setter!(template_shadow_serializable_set, "shadowrootserializable");
bool_attr_getter!(template_shadow_clonable_get, "shadowrootclonable");
bool_attr_setter!(template_shadow_clonable_set, "shadowrootclonable");

pub(super) fn element_get_html(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if node_kind(vm, node) != Some(NodeKind::Element) {
        return Err(type_error("Illegal invocation"));
    }
    super::document_fragments::get_html_impl(vm, host, node, args)
}

pub(super) fn element_set_html_unsafe(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if node_kind(vm, node) != Some(NodeKind::Element) {
        return Err(type_error("Illegal invocation"));
    }
    let html = str_of(vm, host, arg(args, 0));
    super::document_fragments::set_html_unsafe_impl(vm, host, this, node, &html)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn element_set_attribute_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let attr = arg(args, 0);
    let is_attr = attr.is_object()
        && get_prop(vm, host, attr, "nodeType")
            .ok()
            .and_then(|value| value.as_i32())
            == Some(2);
    if !is_attr {
        return Err(type_error(
            "Failed to execute 'setAttributeNode' on 'Element': The provided value is not of type 'Attr'.",
        ));
    }
    if let Ok(owner) = get_prop(vm, host, attr, "ownerElement")
        && !owner.is_nullish()
        && WaveWindState::unwrap_node(vm, owner).is_some_and(|owner_node| owner_node != node)
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "InUseAttributeError",
            "The attribute is already in use.",
        ));
    }
    let mut name = match get_prop(vm, host, attr, "name")? {
        value if !value.is_nullish() => try_str_of(vm, host, value)?,
        _ => String::new(),
    };
    if name.is_empty() {
        name = match get_prop(vm, host, attr, "localName")? {
            value if !value.is_nullish() => try_str_of(vm, host, value)?,
            _ => String::new(),
        };
    }
    if name.is_empty() {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The attribute name is empty.",
        ));
    }
    let value = match get_prop(vm, host, attr, "value")? {
        value if !value.is_nullish() => str_of(vm, host, value),
        _ => String::new(),
    };
    let name_value = str_value(vm, &name);
    let previous = element_get_attribute_node(vm, host, this, &[name_value])?;
    let value_value = str_value(vm, &value);
    element_set_attribute(vm, host, this, &[name_value, value_value])?;
    set_prop(vm, host, attr, "ownerElement", this)?;
    Ok(previous)
}

pub(super) fn element_remove_attribute_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let attr = arg(args, 0);
    let owner = if attr.is_object() {
        get_prop(vm, host, attr, "ownerElement").ok()
    } else {
        None
    };
    let owned = owner
        .and_then(|owner| WaveWindState::unwrap_node(vm, owner))
        .is_some_and(|owner_node| owner_node == node);
    if !owned {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotFoundError",
            "The attribute is not owned by this element.",
        ));
    }
    let name = match get_prop(vm, host, attr, "name")? {
        value if !value.is_nullish() => try_str_of(vm, host, value)?,
        _ => String::new(),
    };
    if !name.is_empty() {
        let name_value = str_value(vm, &name);
        element_remove_attribute(vm, host, this, &[name_value])?;
    }
    set_prop(vm, host, attr, "ownerElement", Value::NULL)?;
    Ok(attr)
}
