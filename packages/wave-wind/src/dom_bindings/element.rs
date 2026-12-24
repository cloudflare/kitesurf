// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element prototype core getters, class list, shadow DOM and animation bindings.

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{install_method, make_js_array, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement};

use super::collections::{bump_dom_epoch, is_in_main_document};
use super::element_attrs::namespace_uri_for;
use super::element_ops::element_bounding_rect;
use super::helpers::{
    arg, attr_bool, attr_reflect_get, attr_string, element_children_of, ext_class_list,
    ext_notify_child_list, get_prop_str, global_proto, make_plain_object,
    make_plain_object_with_proto, next_element_sibling_of, node_children, node_list_value,
    noop_method, prev_element_sibling_of, resolved_promise, set_attr_raw, set_internal, str_of,
    str_value, this_node, wrap_node, wrap_opt,
};
use super::macros::{attr_string_getter, attr_string_setter};
use super::mutation::on_subtree_connected;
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
attr_string_getter!(element_slot_get, "slot");
attr_string_setter!(element_slot_set, "slot");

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
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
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

pub(super) fn element_get_animations(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(make_js_array(vm, host, &[], None))
}

pub(super) fn element_attach_shadow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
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
        None => Err(JsError::new(
            ErrorKind::Error,
            "Shadow root cannot be created on this element",
        )),
    }
}
