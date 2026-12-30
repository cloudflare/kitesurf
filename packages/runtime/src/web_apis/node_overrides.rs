// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Platform overrides for node mutation, cloning, shadow roots and iframe windows.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{NativeFnPtr, Vm, get_element, get_own_property_desc};

use crate::state::{
    WaveWindState, install_accessor, install_ctor, install_method, make_proto, with_state,
    with_state_mut,
};
use crate::traits::{WaveCharacterData, WaveDocument, WaveNode};

use super::helpers::{
    arg, array_len, get_global_prop, get_prop_bool, get_prop_named, illegal_constructor,
    node_child_index, proto_of_global, registry_get, registry_set, set_hidden, set_prop_named,
    str_value, to_bool, unwrap_node_arg, wrap_node_value,
};
use super::event_overrides::{
    body_onblur_get, body_onblur_set, body_onerror_get, body_onerror_set, body_onfocus_get,
    body_onfocus_set, body_onload_get, body_onload_set, body_onresize_get, body_onresize_set,
    body_onscroll_get, body_onscroll_set, call_original_method, document_create_event_override,
    element_click_native, element_remove_override, element_set_attribute_override,
    et_add_event_listener_override, et_remove_event_listener_override, node_append_child_override,
    node_insert_before_override, node_remove_child_override, node_replace_child_override,
    run_node_pre_remove, template_content_get_override,
};
use super::event_dispatch::dispatch_event_override;
use super::range::{RangeNode, range_bounds, set_hidden_range_node};
use super::range_clone::{copy_range_clonable_shadow, mark_range_host_clonable};
use super::node_iterator::doc_create_node_iterator_override;

pub(super) fn range_live_normalize_merge(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    prev: NodeId,
    prev_len: usize,
    child: NodeId,
    parent: NodeId,
    child_index: usize,
) {
    let Ok(ranges_val) = registry_get(vm, host, "liveRanges") else {
        return;
    };
    if !ranges_val.is_object() {
        return;
    }
    let len = array_len(vm, host, ranges_val);
    for i in 0..len {
        let Ok(range_val) = get_element(vm, host, ranges_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(range_obj) = range_val.as_object() else {
            continue;
        };
        let Ok((sc, so, ec, eo)) = range_bounds(vm, host, range_obj) else {
            continue;
        };
        let mut start = (sc, so);
        let mut end = (ec, eo);
        if matches!(sc, RangeNode::Node(n) if n == child) {
            start = (RangeNode::Node(prev), prev_len + so);
        } else if matches!(sc, RangeNode::Node(n) if n == parent) && so == child_index {
            start = (RangeNode::Node(prev), prev_len);
        }
        if matches!(ec, RangeNode::Node(n) if n == child) {
            end = (RangeNode::Node(prev), prev_len + eo);
        } else if matches!(ec, RangeNode::Node(n) if n == parent) && eo == child_index {
            end = (RangeNode::Node(prev), prev_len);
        }
        let _ = set_hidden_range_node(vm, host, range_obj, "__ks_start_container", start.0);
        let _ = set_hidden(
            vm,
            host,
            range_obj,
            "__ks_start_offset",
            Value::from_u32(start.1 as u32),
        );
        let _ = set_hidden_range_node(vm, host, range_obj, "__ks_end_container", end.0);
        let _ = set_hidden(
            vm,
            host,
            range_obj,
            "__ks_end_offset",
            Value::from_u32(end.1 as u32),
        );
    }
}

pub(super) fn normalize_subtree_ranges(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, root: NodeId) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        normalize_node_children(vm, host, node, &mut stack);
    }
}
fn normalize_node_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    stack: &mut Vec<NodeId>,
) {
    let children = with_state(|s| s.page.child_nodes(node));
    let mut prev_text: Option<NodeId> = None;
    for child in children {
        let ty = with_state(|s| s.page.node_type(child));
        if ty == 3 {
            let data = with_state(|s| s.page.data(child).map(str::to_owned).unwrap_or_default());
            if data.is_empty() {
                run_node_pre_remove(vm, host, child);
                let prev = with_state(|s| s.page.prev_sibling(child));
                let next = with_state(|s| s.page.next_sibling(child));
                with_state_mut(|s| {
                    s.page.remove_child(node, child);
                });
                crate::observers::notify_child_list(node, &[], &[child], prev, next);
                continue;
            }
            if let Some(prev) = prev_text {
                let prev_len = with_state(|s| {
                    s.page
                        .data(prev)
                        .map(|d| d.encode_utf16().count())
                        .unwrap_or(0)
                });
                let prev_old = with_state(|s| s.page.data(prev).map(str::to_owned));
                let combined = with_state(|s| {
                    let mut out = s.page.data(prev).unwrap_or("").to_owned();
                    out.push_str(&data);
                    out
                });
                with_state_mut(|s| {
                    s.page.set_data(prev, &combined);
                });
                crate::observers::notify_character_data(prev, prev_old);
                let child_index = with_state(|s| node_child_index(&s.page, node, child));
                range_live_normalize_merge(vm, host, prev, prev_len, child, node, child_index);
                run_node_pre_remove(vm, host, child);
                let prev_sib = with_state(|s| s.page.prev_sibling(child));
                let next_sib = with_state(|s| s.page.next_sibling(child));
                with_state_mut(|s| {
                    s.page.remove_child(node, child);
                });
                crate::observers::notify_child_list(node, &[], &[child], prev_sib, next_sib);
            } else {
                prev_text = Some(child);
            }
        } else {
            stack.push(child);
            prev_text = None;
        }
    }
}

pub(super) fn node_normalize_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    normalize_subtree_ranges(vm, host, node);
    Ok(Value::UNDEFINED)
}

pub(super) fn node_clone_node_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return call_original_method(vm, host, this, args, "origCloneNode");
    };
    if !with_state(|s| s.page.is_fragment(node)) {
        return call_original_method(vm, host, this, args, "origCloneNode");
    }
    let deep = to_bool(vm, arg(args, 0));
    let frag = with_state_mut(|s| s.page.create_document_fragment());
    if deep {
        let kids = with_state(|s| s.page.child_nodes(node));
        for k in kids {
            let child_val = wrap_node_value(vm, k);
            let cloned =
                call_original_method(vm, host, child_val, &[Value::TRUE], "origCloneNode")?;
            if let Some(cloned_node) = WaveWindState::unwrap_node(vm, cloned) {
                copy_range_clonable_shadow(vm, host, k, cloned_node);
                with_state_mut(|s| {
                    s.page.append_child(frag, cloned_node);
                });
            }
        }
    }
    Ok(wrap_node_value(vm, frag))
}

pub(super) fn element_shadow_root_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    let shadow = with_state(|s| {
        let shadow = s.page.doc.element(node).and_then(|el| el.shadow_root())?;
        let open = s
            .page
            .doc
            .shadow_root_data(shadow)
            .map(|d| d.mode == wave_dom::ShadowRootMode::Open)
            .unwrap_or(false);
        if open { Some(shadow) } else { None }
    });
    Ok(match shadow {
        Some(shadow) => wrap_node_value(vm, shadow),
        None => Value::NULL,
    })
}

pub(super) fn shadow_root_host_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    let host_node = with_state(|s| s.page.doc.shadow_root_data(node).map(|d| d.host));
    Ok(match host_node {
        Some(host_node) => wrap_node_value(vm, host_node),
        None => Value::NULL,
    })
}

pub(super) fn element_attach_shadow_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let init = arg(args, 0);
    let clonable = if init.is_object() {
        get_prop_bool(vm, host, init, "clonable")
    } else {
        false
    };
    let result = call_original_method(vm, host, this, args, "origAttachShadow")?;
    if clonable && let Some(node) = WaveWindState::unwrap_node(vm, this) {
        mark_range_host_clonable(vm, host, node);
    }
    Ok(result)
}

pub(super) fn iframe_content_window_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let win = call_original_method(vm, host, this, args, "origIframeContentWindowGetter")?;
    if win.is_object() {
        for name in [
            "Object",
            "Function",
            "Array",
            "TypeError",
            "Error",
            "RangeError",
            "ReferenceError",
            "SyntaxError",
            "EvalError",
            "URIError",
            "Promise",
            "Proxy",
            "Symbol",
            "Map",
            "Set",
            "WeakMap",
            "WeakSet",
            "Node",
            "Element",
            "HTMLElement",
            "Document",
            "DocumentFragment",
            "ShadowRoot",
            "Event",
            "EventTarget",
            "CustomEvent",
            "MouseEvent",
            "NodeFilter",
            "TreeWalker",
            "NodeIterator",
            "Range",
            "Selection",
            "eval",
        ] {
            if get_prop_named(vm, host, win, name)
                .map(|v| !v.is_undefined())
                .unwrap_or(false)
            {
                continue;
            }
            let value = get_global_prop(vm, host, name)?;
            if !value.is_undefined() {
                let _ = set_prop_named(vm, host, win, name, value);
            }
        }
    }
    Ok(win)
}

pub(super) fn install_platform_event_overrides(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if let Some(event_target) = proto_of_global(vm, host, "EventTarget").ok().flatten() {
        install_method(
            vm,
            host,
            event_target,
            "dispatchEvent",
            dispatch_event_override,
        );
        install_method(
            vm,
            host,
            event_target,
            "addEventListener",
            et_add_event_listener_override,
        );
        install_method(
            vm,
            host,
            event_target,
            "removeEventListener",
            et_remove_event_listener_override,
        );
    }
    if let Some(element) = proto_of_global(vm, host, "Element").ok().flatten()
        && let Ok(original) = get_prop_named(vm, host, Value::from_object(element), "setAttribute")
    {
        let _ = registry_set(vm, host, "origSetAttribute", original);
        install_method(
            vm,
            host,
            element,
            "setAttribute",
            element_set_attribute_override,
        );
    }
    if let Some(node_proto) = proto_of_global(vm, host, "Node").ok().flatten() {
        for (key, name, wrapper) in [
            (
                "origRemoveChild",
                "removeChild",
                node_remove_child_override as NativeFnPtr,
            ),
            (
                "origAppendChild",
                "appendChild",
                node_append_child_override as NativeFnPtr,
            ),
            (
                "origInsertBefore",
                "insertBefore",
                node_insert_before_override as NativeFnPtr,
            ),
            (
                "origReplaceChild",
                "replaceChild",
                node_replace_child_override as NativeFnPtr,
            ),
        ] {
            if let Ok(original) = get_prop_named(vm, host, Value::from_object(node_proto), name) {
                let _ = registry_set(vm, host, key, original);
                install_method(vm, host, node_proto, name, wrapper);
            }
        }
        if let Ok(original) = get_prop_named(vm, host, Value::from_object(node_proto), "cloneNode")
        {
            let _ = registry_set(vm, host, "origCloneNode", original);
            install_method(vm, host, node_proto, "cloneNode", node_clone_node_override);
        }
        install_method(vm, host, node_proto, "normalize", node_normalize_override);
    }
    if let Some(element) = proto_of_global(vm, host, "Element").ok().flatten()
        && let Ok(original) = get_prop_named(vm, host, Value::from_object(element), "remove")
    {
        let _ = registry_set(vm, host, "origElementRemove", original);
        install_method(vm, host, element, "remove", element_remove_override);
    }
    if let Some(element) = proto_of_global(vm, host, "Element").ok().flatten() {
        install_accessor(
            vm,
            host,
            element,
            "shadowRoot",
            Some(element_shadow_root_getter),
            None,
        );
        if let Ok(original) = get_prop_named(vm, host, Value::from_object(element), "attachShadow")
        {
            let _ = registry_set(vm, host, "origAttachShadow", original);
            install_method(
                vm,
                host,
                element,
                "attachShadow",
                element_attach_shadow_override,
            );
        }
    }
    if let Some(shadow_root) = proto_of_global(vm, host, "ShadowRoot").ok().flatten() {
        install_accessor(
            vm,
            host,
            shadow_root,
            "host",
            Some(shadow_root_host_getter),
            None,
        );
    }
    if let Some(iframe_proto) = proto_of_global(vm, host, "HTMLIFrameElement")
        .ok()
        .flatten()
    {
        let key = str_value(vm, "contentWindow");
        if let Ok(Some(desc)) =
            get_own_property_desc(vm, host, Value::from_object(iframe_proto), key)
            && let Some(getter) = desc.get
        {
            let _ = registry_set(vm, host, "origIframeContentWindowGetter", getter);
            install_accessor(
                vm,
                host,
                iframe_proto,
                "contentWindow",
                Some(iframe_content_window_override),
                None,
            );
        }
    }
    if let Some(html_element) = proto_of_global(vm, host, "HTMLElement").ok().flatten() {
        install_method(vm, host, html_element, "click", element_click_native);
    }
    if let Some(document) = proto_of_global(vm, host, "Document").ok().flatten() {
        install_method(
            vm,
            host,
            document,
            "createEvent",
            document_create_event_override,
        );
        install_method(
            vm,
            host,
            document,
            "createNodeIterator",
            doc_create_node_iterator_override,
        );
    }
    if let Some(template) = proto_of_global(vm, host, "HTMLTemplateElement")
        .ok()
        .flatten()
    {
        install_accessor(
            vm,
            host,
            template,
            "content",
            Some(template_content_get_override),
            None,
        );
    }
    let html_element = proto_of_global(vm, host, "HTMLElement").ok().flatten();
    let frameset_proto = make_proto(vm, html_element);
    install_ctor(
        vm,
        host,
        "HTMLFrameSetElement",
        frameset_proto,
        illegal_constructor,
    );
    with_state_mut(|s| {
        s.protos
            .tag_protos
            .insert("frameset".to_owned(), frameset_proto);
    });
    let mut body_protos = vec![frameset_proto];
    if let Some(body_proto) = proto_of_global(vm, host, "HTMLBodyElement").ok().flatten() {
        body_protos.push(body_proto);
    }
    for proto in body_protos {
        for (name, get, set) in [
            (
                "onblur",
                body_onblur_get as NativeFnPtr,
                body_onblur_set as NativeFnPtr,
            ),
            (
                "onerror",
                body_onerror_get as NativeFnPtr,
                body_onerror_set as NativeFnPtr,
            ),
            (
                "onfocus",
                body_onfocus_get as NativeFnPtr,
                body_onfocus_set as NativeFnPtr,
            ),
            (
                "onload",
                body_onload_get as NativeFnPtr,
                body_onload_set as NativeFnPtr,
            ),
            (
                "onscroll",
                body_onscroll_get as NativeFnPtr,
                body_onscroll_set as NativeFnPtr,
            ),
            (
                "onresize",
                body_onresize_get as NativeFnPtr,
                body_onresize_set as NativeFnPtr,
            ),
        ] {
            install_accessor(vm, host, proto, name, Some(get), Some(set));
        }
    }
}
