// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Platform overrides for document, element and EventTarget methods and inline handlers.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{Vm, is_callable};

use crate::events::TargetKey;
use crate::state::{WaveWindState, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement, WaveNode};

use super::helpers::{
    arg, arg_string, get_prop_bool, get_prop_named, node_child_index, registry_get, set_hidden,
    set_prop_named, to_bool, unwrap_node_arg, wrap_node_value,
};
use super::event_init::create_event_obj;
use super::event_dispatch::{
    dispatch_event_core, node_attr, node_has_attr, node_tag_lower, target_key_for_value,
};
use super::range::{range_live_insert_node, range_live_pre_remove, range_live_remove_node};
use super::node_iterator::node_iterator_pre_remove;
use super::dom_exception::throw_dom_exception;

pub(super) fn compile_event_handler(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    body: &str,
) -> Option<Value> {
    let source = format!("(function(event){{{body}}})");
    vm.eval_source(&source, host).ok()
}

macro_rules! body_window_handler_pair {
    ($get:ident, $set:ident, $event:literal, $attr:literal) => {
        pub(super) fn $get(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            if let Some(node) = WaveWindState::unwrap_node(vm, this) {
                let existing = with_state(|s| s.events.get_inline_handler(TargetKey::Window, atom));
                if existing.is_nullish()
                    && let Some(body) = node_attr(node, $attr)
                    && let Some(func) = compile_event_handler(vm, host, &body)
                {
                    with_state_mut(|s| s.events.set_inline_handler(TargetKey::Window, atom, func));
                }
            }
            Ok(with_state(|s| {
                s.events.get_inline_handler(TargetKey::Window, atom)
            }))
        }
        pub(super) fn $set(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            let value = arg(args, 0);
            let handler = if is_callable(vm, value) {
                value
            } else {
                Value::NULL
            };
            with_state_mut(|s| {
                s.events
                    .set_inline_handler(TargetKey::Window, atom, handler)
            });
            Ok(Value::UNDEFINED)
        }
    };
}

body_window_handler_pair!(body_onblur_get, body_onblur_set, "blur", "onblur");
body_window_handler_pair!(body_onerror_get, body_onerror_set, "error", "onerror");
body_window_handler_pair!(body_onfocus_get, body_onfocus_set, "focus", "onfocus");
body_window_handler_pair!(body_onload_get, body_onload_set, "load", "onload");
body_window_handler_pair!(body_onscroll_get, body_onscroll_set, "scroll", "onscroll");
body_window_handler_pair!(body_onresize_get, body_onresize_set, "resize", "onresize");

pub(super) fn document_create_event_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let interface = arg_string(vm, host, args, 0)?;
    let kind = if interface.is_empty() {
        "Event".to_owned()
    } else {
        interface
    };
    let event = create_event_obj(vm, host, &kind, "", false, false);
    if let Some(obj) = event.as_object() {
        let _ = set_prop_named(vm, host, event, "isTrusted", Value::FALSE);
        let _ = set_hidden(vm, host, obj, "__ks_initialized", Value::FALSE);
    }
    Ok(event)
}

pub(super) fn perform_click_on_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    if node_has_attr(node, "disabled") {
        return;
    }
    let event = create_event_obj(vm, host, "MouseEvent", "click", true, true);
    if event.is_object() {
        let _ = set_prop_named(vm, host, event, "detail", Value::from_i32(1));
        let _ = set_prop_named(vm, host, event, "isTrusted", Value::FALSE);
    }
    let target_val = wrap_node_value(vm, node);
    let _ = dispatch_event_core(vm, host, TargetKey::Node(node), target_val, event);
}

pub(super) fn element_click_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    perform_click_on_node(vm, host, node);
    Ok(Value::UNDEFINED)
}

pub(super) fn template_content_get_override(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    let content = with_state_mut(|s| {
        let frag = match s.page.template_content(node) {
            Some(frag) => frag,
            None => {
                let frag = s.page.create_document_fragment();
                s.page.doc.set_template_contents(node, Some(frag));
                frag
            }
        };
        s.page.fragments.insert(frag);
        frag
    });
    Ok(wrap_node_value(vm, content))
}

pub(super) fn handler_event_name_for_attr(attr: &str) -> Option<&'static str> {
    match attr {
        "onblur" => Some("blur"),
        "onerror" => Some("error"),
        "onfocus" => Some("focus"),
        "onload" => Some("load"),
        "onscroll" => Some("scroll"),
        "onresize" => Some("resize"),
        _ => None,
    }
}

pub(super) fn element_set_attribute_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let original = registry_get(vm, host, "origSetAttribute")?;
    let result = vm.call_value(original, this, args, host)?;
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        let attr = arg_string(vm, host, args, 0)?.to_ascii_lowercase();
        let tag = node_tag_lower(node);
        if tag == "body" || tag == "frameset" {
            if let Some(event_name) = handler_event_name_for_attr(&attr)
                && let Some(body) = node_attr(node, &attr)
                && let Some(func) = compile_event_handler(vm, host, &body)
            {
                let atom = vm.intern(event_name);
                with_state_mut(|s| s.events.set_inline_handler(TargetKey::Window, atom, func));
            }
        } else if let Some(event_name) = attr.strip_prefix("on").filter(|name| !name.is_empty())
            && let Some(body) = node_attr(node, &attr)
            && let Some(func) = compile_event_handler(vm, host, &body)
        {
            let atom = vm.intern(event_name);
            with_state_mut(|s| {
                s.events
                    .set_inline_handler(TargetKey::Node(node), atom, func)
            });
        }
    }
    Ok(result)
}

pub(super) fn et_add_event_listener_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(key) = target_key_for_value(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let event_type = arg_string(vm, host, args, 0)?;
    let callback = arg(args, 1);
    if callback.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    if !callback.is_object() && !is_callable(vm, callback) {
        return Ok(Value::UNDEFINED);
    }
    let options = arg(args, 2);
    let (capture, once, passive, signal) = if options.is_object() {
        (
            get_prop_bool(vm, host, options, "capture"),
            get_prop_bool(vm, host, options, "once"),
            get_prop_bool(vm, host, options, "passive"),
            get_prop_named(vm, host, options, "signal").unwrap_or(Value::UNDEFINED),
        )
    } else {
        (to_bool(vm, options), false, false, Value::UNDEFINED)
    };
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

pub(super) fn et_remove_event_listener_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(key) = target_key_for_value(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let event_type = arg_string(vm, host, args, 0)?;
    let callback = arg(args, 1);
    let options = arg(args, 2);
    let capture = if options.is_object() {
        get_prop_bool(vm, host, options, "capture")
    } else {
        to_bool(vm, options)
    };
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events.remove_listener(key, atom, callback, capture);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn run_node_pre_remove(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, removed: NodeId) {
    node_iterator_pre_remove(vm, host, removed);
    range_live_pre_remove(vm, host, removed);
}

pub(super) fn call_original_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    key: &str,
) -> Result<Value, JsError> {
    let original = registry_get(vm, host, key)?;
    vm.call_value(original, this, args, host)
}

pub(super) fn node_old_place(node: NodeId) -> Option<(NodeId, usize)> {
    with_state(|s| {
        let parent = s.page.parent_node(node)?;
        let index = node_child_index(&s.page, parent, node);
        Some((parent, index))
    })
}

pub(super) fn node_insert_validate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    child: NodeId,
) -> Result<(), JsError> {
    let (parent_ty, child_ty, cycle) = with_state(|s| {
        (
            s.page.node_type(parent),
            s.page.node_type(child),
            child == parent || s.page.contains(child, parent),
        )
    });
    if !matches!(parent_ty, 1 | 9 | 11) || child_ty == 2 || child_ty == 9 {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "The node cannot be inserted into this parent.",
        ));
    }
    if child_ty == 10 && parent_ty != 9 {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "A doctype can only be a child of a Document.",
        ));
    }
    if cycle {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Cannot insert an ancestor into a descendant.",
        ));
    }
    Ok(())
}

pub(super) fn node_apply_insert_updates(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: Option<NodeId>,
    child: Option<NodeId>,
    fragment_children: Option<Vec<NodeId>>,
) {
    let Some(parent) = parent else {
        return;
    };
    if let Some(kids) = fragment_children {
        for kid in kids {
            if with_state(|s| s.page.parent_node(kid) == Some(parent)) {
                let index = with_state(|s| node_child_index(&s.page, parent, kid));
                range_live_insert_node(vm, host, parent, index);
            }
        }
        return;
    }
    let Some(child) = child else {
        return;
    };
    if with_state(|s| s.page.parent_node(child) == Some(parent)) {
        let index = with_state(|s| node_child_index(&s.page, parent, child));
        range_live_insert_node(vm, host, parent, index);
    }
}

pub(super) fn node_fragment_children(child: Option<NodeId>) -> Option<Vec<NodeId>> {
    let child = child?;
    with_state(|s| s.page.is_fragment(child).then(|| s.page.child_nodes(child)))
}

pub(super) fn node_remove_child_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = WaveWindState::unwrap_node(vm, this);
    let child = WaveWindState::unwrap_node(vm, arg(args, 0));
    let old = match (parent, child) {
        (Some(p), Some(c)) if with_state(|s| s.page.parent_node(c) == Some(p)) => {
            let index = with_state(|s| node_child_index(&s.page, p, c));
            Some((p, index))
        }
        _ => None,
    };
    if let (Some(c), Some(_)) = (child, old) {
        node_iterator_pre_remove(vm, host, c);
    }
    let result = call_original_method(vm, host, this, args, "origRemoveChild")?;
    if let (Some(c), Some((p, index))) = (child, old) {
        range_live_remove_node(vm, host, c, p, index);
    }
    Ok(result)
}

pub(super) fn node_append_child_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = WaveWindState::unwrap_node(vm, this);
    let child = WaveWindState::unwrap_node(vm, arg(args, 0));
    if let (Some(p), Some(c)) = (target, child) {
        node_insert_validate(vm, host, p, c)?;
    }
    let old = child.and_then(node_old_place);
    let fragment_children = node_fragment_children(child);
    if let (Some(c), Some(_)) = (child, old) {
        node_iterator_pre_remove(vm, host, c);
    }
    let result = call_original_method(vm, host, this, args, "origAppendChild")?;
    if let (Some(c), Some((p, index))) = (child, old) {
        range_live_remove_node(vm, host, c, p, index);
    }
    node_apply_insert_updates(vm, host, target, child, fragment_children);
    Ok(result)
}

pub(super) fn node_insert_before_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = WaveWindState::unwrap_node(vm, this);
    let child = WaveWindState::unwrap_node(vm, arg(args, 0));
    let ref_val = arg(args, 1);
    let reference = if ref_val.is_nullish() {
        None
    } else {
        match WaveWindState::unwrap_node(vm, ref_val) {
            Some(r) => Some(r),
            None => return call_original_method(vm, host, this, args, "origInsertBefore"),
        }
    };
    if let (Some(p), Some(c)) = (target, child) {
        if reference == Some(c) {
            return call_original_method(vm, host, this, args, "origInsertBefore");
        }
        node_insert_validate(vm, host, p, c)?;
        if let Some(r) = reference
            && with_state(|s| s.page.parent_node(r) != Some(p))
        {
            return Err(throw_dom_exception(
                vm,
                host,
                "NotFoundError",
                "The reference node is not a child of this parent.",
            ));
        }
    }
    let old = child.and_then(node_old_place);
    let fragment_children = node_fragment_children(child);
    if let (Some(c), Some(_)) = (child, old) {
        node_iterator_pre_remove(vm, host, c);
    }
    let result = call_original_method(vm, host, this, args, "origInsertBefore")?;
    if let (Some(c), Some((p, index))) = (child, old) {
        range_live_remove_node(vm, host, c, p, index);
    }
    node_apply_insert_updates(vm, host, target, child, fragment_children);
    Ok(result)
}

pub(super) fn node_replace_child_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = WaveWindState::unwrap_node(vm, this);
    let new_child = WaveWindState::unwrap_node(vm, arg(args, 0));
    let old_child = WaveWindState::unwrap_node(vm, arg(args, 1));
    if let (Some(p), Some(n), Some(o)) = (target, new_child, old_child) {
        if with_state(|s| s.page.parent_node(o) != Some(p)) {
            return call_original_method(vm, host, this, args, "origReplaceChild");
        }
        if n == o {
            let old_index = with_state(|s| node_child_index(&s.page, p, o));
            range_live_remove_node(vm, host, o, p, old_index);
            range_live_insert_node(vm, host, p, old_index);
            return Ok(arg(args, 1));
        }
        node_insert_validate(vm, host, p, n)?;
        let old_o = node_old_place(o);
        let old_n = node_old_place(n);
        if old_o.is_some() {
            node_iterator_pre_remove(vm, host, o);
        }
        if old_n.is_some() {
            node_iterator_pre_remove(vm, host, n);
        }
        let result = call_original_method(vm, host, this, args, "origReplaceChild")?;
        if let Some((op, oi)) = old_o {
            range_live_remove_node(vm, host, o, op, oi);
        }
        if let Some((np, ni)) = old_n {
            range_live_remove_node(vm, host, n, np, ni);
        }
        if with_state(|s| s.page.parent_node(n)) == Some(p) {
            let index = with_state(|s| node_child_index(&s.page, p, n));
            range_live_insert_node(vm, host, p, index);
        }
        return Ok(result);
    }
    call_original_method(vm, host, this, args, "origReplaceChild")
}

pub(super) fn element_remove_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(node) = WaveWindState::unwrap_node(vm, this)
        && with_state(|s| s.page.parent_node(node).is_some())
    {
        run_node_pre_remove(vm, host, node);
    }
    call_original_method(vm, host, this, args, "origElementRemove")
}
