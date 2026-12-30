// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Event dispatch: capture, at-target and bubble passes plus activation behavior.

use markup5ever::LocalName;
use wave_dom::{Document, NodeId, NodeKind};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::module::runtime::{error_value, take_thrown_value};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, delete_property, get_element, get_own_property_desc, is_callable};

use crate::events::{TargetKey, event_category_bit, invoke_listener};
use crate::state::{
    WaveWindState, install_method, make_js_array, type_error, with_state, with_state_mut,
};
use crate::strings::with_js_str;
use crate::traits::{WaveElement, WaveNode};

use super::helpers::{
    arg, arg_string, array_len, bool_val, define_hidden, define_prop, get_hidden, get_prop_bool,
    get_prop_named, global_object_value, new_object_with_proto, proto_of_global, registry_get,
    registry_set, set_hidden, set_prop_named, str_value, to_bool, value_to_string, wrap_node_value,
};
use super::event_init::create_event_obj;
use crate::script_gate::{compile_event_handler, JAVASCRIPT_URL};
use super::event_overrides::perform_click_on_node;
use super::location_history::dispatch_hashchange;
use super::dom_exception::throw_dom_exception;

// ---------------------------------------------------------------------------
// Event dispatch (capture / at-target / bubble + activation behavior)
// ---------------------------------------------------------------------------

pub(super) fn target_key_for_value(vm: &Vm, this: Value) -> Option<TargetKey> {
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        return Some(TargetKey::Node(node));
    }
    let id = this.as_object()?;
    if vm.global_object == Some(id) {
        return Some(TargetKey::Window);
    }
    Some(TargetKey::Object(id))
}

pub(super) fn target_key_value(vm: &mut Vm, key: TargetKey) -> Value {
    match key {
        TargetKey::Window => global_object_value(vm),
        TargetKey::Node(node) => wrap_node_value(vm, node),
        TargetKey::Object(id) => Value::from_object(id),
    }
}

pub(super) fn event_hidden_flag(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
    name: &str,
) -> bool {
    let Some(obj) = event.as_object() else {
        return false;
    };
    get_hidden(vm, host, obj, name)
        .map(|v| to_bool(vm, v))
        .unwrap_or(false)
}

pub(super) fn event_stop_propagation_flag(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
) -> bool {
    event_hidden_flag(vm, host, event, "__ks_stopPropagation")
}

pub(super) fn event_stop_immediate_flag(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
) -> bool {
    event_hidden_flag(vm, host, event, "__ks_stopImmediatePropagation")
}

pub(super) fn event_kind_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> String {
    let Some(obj) = event.as_object() else {
        return String::new();
    };
    match get_hidden(vm, host, obj, "__ks_kind") {
        Ok(v) if v.is_string() => with_js_str(vm, v, |s| s.to_owned()),
        _ => String::new(),
    }
}

pub(super) fn invoke_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    listener: Value,
    current: Value,
    event: Value,
) -> Result<Value, JsError> {
    if is_callable(vm, listener) {
        return vm.call_value(listener, current, &[event], host);
    }
    if listener.is_object() {
        let handler = get_prop_named(vm, host, listener, "handleEvent")?;
        if is_callable(vm, handler) {
            return vm.call_value(handler, listener, &[event], host);
        }
        return Ok(Value::UNDEFINED);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn install_event_listener_spec_overrides(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if let Some(event_target) = proto_of_global(vm, host, "EventTarget").ok().flatten() {
        install_method(
            vm,
            host,
            event_target,
            "addEventListener",
            et_add_event_listener_spec,
        );
        install_method(
            vm,
            host,
            event_target,
            "removeEventListener",
            et_remove_event_listener_spec,
        );
    }
}

#[derive(Clone)]
struct ListenerMeta {
    event_type: String,
    capture: bool,
    once: bool,
    passive: bool,
    callback: Value,
}

fn read_listener_metas(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<ListenerMeta>, JsError> {
    let array = get_hidden(vm, host, obj, "__ks_listener_metas")?;
    if !array.is_object() {
        return Ok(Vec::new());
    }
    let len = array_len(vm, host, array);
    let mut out = Vec::with_capacity(len / 5);
    let mut i = 0;
    while i + 4 < len {
        let t = get_element(vm, host, array, Value::from_i32(i as i32))?;
        let event_type = value_to_string(vm, host, t)?;
        let c = get_element(vm, host, array, Value::from_i32((i + 1) as i32))?;
        let o = get_element(vm, host, array, Value::from_i32((i + 2) as i32))?;
        let p = get_element(vm, host, array, Value::from_i32((i + 3) as i32))?;
        let callback = get_element(vm, host, array, Value::from_i32((i + 4) as i32))?;
        out.push(ListenerMeta {
            event_type,
            capture: to_bool(vm, c),
            once: to_bool(vm, o),
            passive: to_bool(vm, p),
            callback,
        });
        i += 5;
    }
    Ok(out)
}

fn write_listener_metas(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    metas: &[ListenerMeta],
) -> Result<(), JsError> {
    let mut flat = Vec::with_capacity(metas.len() * 5);
    for meta in metas {
        flat.push(str_value(vm, &meta.event_type));
        flat.push(bool_val(meta.capture));
        flat.push(bool_val(meta.once));
        flat.push(bool_val(meta.passive));
        flat.push(meta.callback);
    }
    let array = make_js_array(vm, host, &flat, None);
    define_hidden(vm, host, obj, "__ks_listener_metas", array);
    Ok(())
}

fn find_meta(
    metas: &[ListenerMeta],
    event_type: &str,
    callback: Value,
    capture: bool,
) -> Option<usize> {
    metas.iter().position(|meta| {
        meta.event_type.as_str() == event_type
            && meta.callback == callback
            && meta.capture == capture
    })
}

fn remove_listener_on_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    event_type: &str,
    callback: Value,
    capture: bool,
) -> Result<(), JsError> {
    if let Some(key) = target_key_for_value(vm, target) {
        let atom = vm.intern(event_type);
        with_state_mut(|s| {
            s.events.remove_listener(key, atom, callback, capture);
        });
    }
    if let Some(obj) = target.as_object() {
        let mut metas = read_listener_metas(vm, host, obj)?;
        if let Some(index) = find_meta(&metas, event_type, callback, capture) {
            metas.remove(index);
            write_listener_metas(vm, host, obj, &metas)?;
        }
    }
    Ok(())
}

fn abort_listener_forward(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(obj) = this.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let target = get_hidden(vm, host, obj, "__ks_abort_target")?;
    let type_val = get_hidden(vm, host, obj, "__ks_abort_type")?;
    let capture_val = get_hidden(vm, host, obj, "__ks_abort_capture")?;
    let capture = to_bool(vm, capture_val);
    let callback = get_hidden(vm, host, obj, "__ks_abort_callback")?;
    let event_type = value_to_string(vm, host, type_val)?;
    remove_listener_on_target(vm, host, target, &event_type, callback, capture)?;
    Ok(Value::UNDEFINED)
}

fn register_abort_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    signal: Value,
    target: Value,
    event_type: &str,
    callback: Value,
    capture: bool,
) -> Result<(), JsError> {
    let Some(signal_obj) = signal.as_object() else {
        return Ok(());
    };
    let listener = new_object_with_proto(vm, None);
    let handler_atom = vm.intern("__ks_abortForward");
    let handler = vm.register_native(handler_atom, abort_listener_forward);
    define_prop(vm, host, listener, "handleEvent", handler);
    define_hidden(vm, host, listener, "__ks_abort_target", target);
    let type_val = str_value(vm, event_type);
    define_hidden(vm, host, listener, "__ks_abort_type", type_val);
    define_hidden(vm, host, listener, "__ks_abort_capture", bool_val(capture));
    define_hidden(vm, host, listener, "__ks_abort_callback", callback);
    let listener_val = Value::from_object(listener);
    let key = if vm.global_object == Some(signal_obj) {
        TargetKey::Window
    } else {
        TargetKey::Object(signal_obj)
    };
    let atom = vm.intern("abort");
    with_state_mut(|s| {
        s.events
            .add_listener(key, atom, "abort", listener_val, false, false, false);
    });
    Ok(())
}

pub(super) fn add_event_listener_impl(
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
    let (capture, once, passive, signal) = if options.is_object() {
        let capture = get_prop_bool(vm, host, options, "capture");
        let once = get_prop_bool(vm, host, options, "once");
        let passive = get_prop_bool(vm, host, options, "passive");
        let signal = get_prop_named(vm, host, options, "signal").unwrap_or(Value::UNDEFINED);
        (capture, once, passive, signal)
    } else {
        (to_bool(vm, options), false, false, Value::UNDEFINED)
    };
    if !signal.is_undefined() && !signal.is_object() {
        return Err(type_error("signal must be an AbortSignal"));
    }
    if callback.is_nullish() || (!callback.is_object() && !is_callable(vm, callback)) {
        return Ok(Value::UNDEFINED);
    }
    if event_type.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    if signal.is_object() && get_prop_bool(vm, host, signal, "aborted") {
        return Ok(Value::UNDEFINED);
    }
    let target_obj = this.as_object();
    let mut metas = match target_obj {
        Some(obj) => read_listener_metas(vm, host, obj)?,
        None => Vec::new(),
    };
    let mut added = false;
    if find_meta(&metas, &event_type, callback, capture).is_none() {
        let atom = vm.intern(&event_type);
        with_state_mut(|s| {
            s.events
                .add_listener(key, atom, &event_type, callback, capture, false, passive);
        });
        if target_obj.is_some() {
            metas.push(ListenerMeta {
                event_type: event_type.clone(),
                capture,
                once,
                passive,
                callback,
            });
            if let Some(obj) = target_obj {
                write_listener_metas(vm, host, obj, &metas)?;
            }
            added = true;
        }
    }
    if added && signal.is_object() {
        register_abort_listener(vm, host, signal, this, &event_type, callback, capture)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn remove_event_listener_impl(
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
    if let Some(obj) = this.as_object() {
        let mut metas = read_listener_metas(vm, host, obj)?;
        if let Some(index) = find_meta(&metas, &event_type, callback, capture) {
            metas.remove(index);
            write_listener_metas(vm, host, obj, &metas)?;
        }
    }
    Ok(Value::UNDEFINED)
}

fn et_add_event_listener_spec(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    add_event_listener_impl(vm, host, this, args)
}

fn et_remove_event_listener_spec(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    remove_event_listener_impl(vm, host, this, args)
}

pub(super) fn invoke_window_onerror(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: Value,
    event: Value,
) -> Result<Value, JsError> {
    let message = get_prop_named(vm, host, event, "message").unwrap_or(Value::UNDEFINED);
    let filename = get_prop_named(vm, host, event, "filename").unwrap_or(Value::UNDEFINED);
    let lineno = get_prop_named(vm, host, event, "lineno").unwrap_or(Value::from_i32(0));
    let colno = get_prop_named(vm, host, event, "colno").unwrap_or(Value::from_i32(0));
    let error = get_prop_named(vm, host, event, "error").unwrap_or(Value::UNDEFINED);
    let global = global_object_value(vm);
    vm.call_value(
        handler,
        global,
        &[message, filename, lineno, colno, error],
        host,
    )
}

pub(super) fn report_uncaught_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    thrown: Value,
    message: &str,
) {
    with_state_mut(|s| s.errors.push(message.to_owned()));
    let event = create_event_obj(vm, host, "ErrorEvent", "error", false, true);
    if let Some(obj) = event.as_object() {
        let message_val = str_value(vm, message);
        let _ = set_prop_named(vm, host, event, "message", message_val);
        let _ = set_prop_named(vm, host, event, "error", thrown);
        let _ = set_hidden(vm, host, obj, "__ks_initialized", Value::TRUE);
    }
    let _ = dispatch_window_event_value(vm, host, event);
}

fn passive_noop_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    let existing = registry_get(vm, host, "passiveNoop")?;
    if is_callable(vm, existing) {
        return Ok(existing);
    }
    let atom = vm.intern("preventDefault");
    let func = vm.register_native(atom, passive_prevent_default_noop);
    registry_set(vm, host, "passiveNoop", func)?;
    Ok(func)
}

fn passive_prevent_default_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn invoke_passive_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    listener: Value,
    current: Value,
    event_val: Value,
) -> Result<Value, JsError> {
    let Some(obj) = event_val.as_object() else {
        return invoke_event_listener(vm, host, listener, current, event_val);
    };
    let saved = get_prop_named(vm, host, event_val, "defaultPrevented").unwrap_or(Value::FALSE);
    let noop = passive_noop_value(vm, host)?;
    define_prop(vm, host, obj, "preventDefault", noop);
    define_prop(vm, host, obj, "returnValue", bool_val(!to_bool(vm, saved)));
    let result = invoke_event_listener(vm, host, listener, current, event_val);
    let pd_atom = vm.intern("preventDefault");
    let rv_atom = vm.intern("returnValue");
    let _ = delete_property(vm, host, event_val, pd_atom);
    let _ = delete_property(vm, host, event_val, rv_atom);
    let _ = set_prop_named(vm, host, event_val, "defaultPrevented", saved);
    result
}

pub(super) fn dispatch_invoke_pass(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    key: TargetKey,
    event_type: &str,
    capture_phase: bool,
    current: Value,
    event_val: Value,
) -> (bool, Vec<Value>) {
    let atom = vm.intern(event_type);
    let cat_bit = event_category_bit(event_type);
    let listeners = with_state_mut(|s| {
        s.events
            .take_matching(key, atom, cat_bit, capture_phase, false)
    });
    let base = vm.enter_host_roots();
    for &listener in &listeners {
        vm.root_temp(listener);
    }
    let window_onerror = if key == TargetKey::Window && event_type == "error" {
        let handler = with_state(|s| s.events.get_inline_handler(TargetKey::Window, atom));
        if handler.is_object() {
            Some(handler)
        } else {
            None
        }
    } else {
        None
    };
    let initial_metas = current
        .as_object()
        .and_then(|obj| read_listener_metas(vm, host, obj).ok())
        .unwrap_or_default();
    let mut stop = false;
    for &listener in &listeners {
        if event_stop_immediate_flag(vm, host, event_val) {
            stop = true;
            break;
        }
        let managed = find_meta(&initial_metas, event_type, listener, capture_phase).is_some();
        let meta = if managed {
            let fresh = current
                .as_object()
                .and_then(|obj| read_listener_metas(vm, host, obj).ok());
            let active = fresh.unwrap_or_default().into_iter().find(|m| {
                m.event_type.as_str() == event_type
                    && m.callback == listener
                    && m.capture == capture_phase
            });
            let Some(active) = active else {
                continue;
            };
            if active.once {
                let _ = remove_listener_on_target(
                    vm,
                    host,
                    current,
                    event_type,
                    listener,
                    capture_phase,
                );
            }
            Some(active)
        } else {
            None
        };
        let passive = meta.as_ref().is_some_and(|m| m.passive);
        let result = if window_onerror == Some(listener) {
            invoke_window_onerror(vm, host, listener, event_val)
        } else if passive {
            invoke_passive_listener(vm, host, listener, current, event_val)
        } else {
            invoke_event_listener(vm, host, listener, current, event_val)
        };
        if let Err(err) = result {
            if key == TargetKey::Window && event_type == "error" {
                with_state_mut(|s| s.errors.push(format!("{err:?}")));
            } else {
                let thrown = take_thrown_value(vm, &err).unwrap_or_else(|| error_value(vm, &err));
                let message =
                    value_to_string(vm, host, thrown).unwrap_or_else(|_| format!("{err:?}"));
                report_uncaught_error(vm, host, thrown, &message);
            }
        }
        if event_stop_immediate_flag(vm, host, event_val) {
            stop = true;
            break;
        }
    }
    vm.exit_host_roots(base);
    (stop, listeners)
}

pub(super) fn ensure_inline_handler_from_attr(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    key: TargetKey,
    event_type: &str,
) {
    let TargetKey::Node(node) = key else {
        return;
    };
    let atom = vm.intern(event_type);
    let existing = with_state(|s| s.events.get_inline_handler(key, atom));
    if !existing.is_nullish() {
        return;
    }
    let attr_name = format!("on{event_type}");
    let Some(body) = node_attr(node, &attr_name) else {
        return;
    };
    let Some(func) = compile_event_handler(vm, host, &body) else {
        return;
    };
    with_state_mut(|s| s.events.set_inline_handler(key, atom, func));
}

pub(super) fn node_tag_lower(node: NodeId) -> String {
    with_state(|s| {
        s.page
            .local_name(node)
            .map(|n| n.to_string())
            .unwrap_or_default()
    })
}

pub(super) fn node_has_attr(node: NodeId, name: &str) -> bool {
    let local = LocalName::from(name);
    with_state(|s| s.page.has_attribute(node, &local))
}

pub(super) fn node_attr(node: NodeId, name: &str) -> Option<String> {
    let local = LocalName::from(name);
    with_state(|s| {
        s.page
            .get_attribute(node, &local)
            .map(|(_, v)| v.to_owned())
    })
}

pub(super) fn input_type_of_node(node: NodeId) -> String {
    node_attr(node, "type")
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "text".to_owned())
}

pub(super) fn is_checkable_node(node: NodeId) -> bool {
    node_tag_lower(node) == "input"
        && matches!(input_type_of_node(node).as_str(), "checkbox" | "radio")
}

pub(super) fn node_has_activation_behavior(node: NodeId) -> bool {
    let tag = node_tag_lower(node);
    match tag.as_str() {
        "a" | "area" => node_has_attr(node, "href"),
        "button" | "label" | "summary" => true,
        "input" => matches!(
            input_type_of_node(node).as_str(),
            "checkbox" | "radio" | "submit" | "image" | "reset" | "button"
        ),
        _ => false,
    }
}

pub(super) fn find_checked_radio_peer(node: NodeId, name: &str) -> Option<NodeId> {
    if name.is_empty() {
        return None;
    }
    let root = with_state(|s| s.page.get_root_node(node));
    let candidates = with_state(|s| s.page.get_elements_by_tag_name(root, "input"));
    for candidate in candidates {
        if candidate == node {
            continue;
        }
        if node_tag_lower(candidate) == "input"
            && input_type_of_node(candidate) == "radio"
            && node_attr(candidate, "name").as_deref() == Some(name)
            && with_state(|s| s.page.input_checked(candidate))
        {
            return Some(candidate);
        }
    }
    None
}

pub(super) fn find_ancestor_form(node: NodeId) -> Option<NodeId> {
    let mut cur = with_state(|s| s.page.parent_node(node));
    while let Some(n) = cur {
        if node_tag_lower(n) == "form" {
            return Some(n);
        }
        cur = with_state(|s| s.page.parent_node(n));
    }
    None
}

pub(super) fn find_labelable_descendant(node: NodeId) -> Option<NodeId> {
    let tag = node_tag_lower(node);
    if matches!(
        tag.as_str(),
        "input" | "button" | "select" | "textarea" | "meter" | "output" | "progress"
    ) {
        if tag == "input" && input_type_of_node(node) == "hidden" {
            return None;
        }
        return Some(node);
    }
    let children = with_state(|s| s.page.child_nodes(node));
    for child in children {
        if let Some(found) = find_labelable_descendant(child) {
            return Some(found);
        }
    }
    None
}

pub(super) fn find_label_control(label: NodeId) -> Option<NodeId> {
    if let Some(for_id) = node_attr(label, "for") {
        let id = for_id.trim().to_owned();
        if !id.is_empty() {
            let root = with_state(|s| s.page.get_root_node(label));
            let all = with_state(|s| s.page.get_elements_by_tag_name(root, "*"));
            for candidate in all {
                if node_attr(candidate, "id").as_deref() == Some(id.as_str()) {
                    return Some(candidate);
                }
            }
        }
    }
    let children = with_state(|s| s.page.child_nodes(label));
    for child in children {
        if let Some(found) = find_labelable_descendant(child) {
            return Some(found);
        }
    }
    None
}

pub(super) fn run_activation_behavior(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    target_node: Option<NodeId>,
) {
    let tag = node_tag_lower(node);
    match tag.as_str() {
        "a" | "area" => {
            if let Some(href) = node_attr(node, "href") {
                if let Some(code) = href.strip_prefix("javascript:") {
                    let code = code.to_owned();
                    if crate::script_gate::allowed(JAVASCRIPT_URL, &code, None) {
                        let _ = vm.eval_source(&code, host);
                    }
                } else if let Some(resolved) = with_state(|s| s.resolve_url(&href)) {
                    let old_url = with_state(|s| s.url.clone());
                    let same_document =
                        resolved.as_str().split('#').next() == old_url.as_str().split('#').next();
                    if same_document && resolved != old_url {
                        with_state_mut(|s| s.url = resolved.clone());
                        let _ = dispatch_hashchange(vm, host, old_url.as_str(), resolved.as_str());
                    }
                }
            }
        }
        "button" | "input" => {
            let ty = if tag == "button" {
                let raw = node_attr(node, "type")
                    .map(|t| t.trim().to_ascii_lowercase())
                    .filter(|t| !t.is_empty());
                match raw {
                    Some(t) => t,
                    None if node_has_attr(node, "command") || node_has_attr(node, "commandfor") => {
                        "button".to_owned()
                    }
                    None => "submit".to_owned(),
                }
            } else {
                input_type_of_node(node)
            };
            if matches!(ty.as_str(), "submit" | "image" | "reset")
                && !node_has_attr(node, "disabled")
                && let Some(form) = find_ancestor_form(node)
                && with_state(|s| s.page.is_connected(form))
            {
                let event_type = if ty == "reset" { "reset" } else { "submit" };
                let event = create_event_obj(vm, host, "Event", event_type, true, true);
                let form_val = wrap_node_value(vm, form);
                let _ = dispatch_event_core(vm, host, TargetKey::Node(form), form_val, event);
            }
        }
        "label" => {
            let target_is_interactive = target_node.is_some_and(|target| {
                target != node
                    && matches!(
                        node_tag_lower(target).as_str(),
                        "input"
                            | "button"
                            | "select"
                            | "textarea"
                            | "a"
                            | "area"
                            | "audio"
                            | "video"
                            | "details"
                            | "iframe"
                            | "label"
                            | "summary"
                    )
            });
            if !target_is_interactive
                && let Some(control) = find_label_control(node)
                && !node_has_attr(control, "disabled")
            {
                perform_click_on_node(vm, host, control);
            }
        }
        "summary" => {
            if let Some(details) = with_state(|s| s.page.parent_node(node))
                && node_tag_lower(details) == "details"
            {
                if node_has_attr(details, "open") {
                    let local = LocalName::from("open");
                    with_state_mut(|s| {
                        s.page.remove_attribute(details, &local);
                    });
                } else {
                    let local = LocalName::from("open");
                    with_state_mut(|s| {
                        s.page.set_attribute(details, local, "");
                    });
                }
                let event = create_event_obj(vm, host, "Event", "toggle", false, false);
                let details_val = wrap_node_value(vm, details);
                let _ = dispatch_event_core(vm, host, TargetKey::Node(details), details_val, event);
            }
        }
        _ => {}
    }
}

fn invoke_inline_handler(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_val: Value,
    current: Value,
    event_val: Value,
    event_type: &str,
    listeners: &[Value],
) {
    let on_name = format!("on{event_type}");
    let on_value = str_value(vm, &on_name);
    if let Ok(Some(desc)) = get_own_property_desc(vm, host, target_val, on_value)
        && let Some(handler) = desc.value
        && is_callable(vm, handler)
        && !listeners.contains(&handler)
        && let Err(err) = invoke_listener(vm, host, handler, current, event_val)
    {
        with_state_mut(|s| s.errors.push(format!("{err:?}")));
    }
}

fn build_event_path(doc: &Document, target: TargetKey, composed: bool) -> (Vec<TargetKey>, bool) {
    let mut path = Vec::with_capacity(16);
    let mut has_shadow = false;
    match target {
        TargetKey::Window => path.push(TargetKey::Window),
        TargetKey::Object(id) => path.push(TargetKey::Object(id)),
        TargetKey::Node(start) => {
            let mut cur = Some(start);
            let mut reached_root = false;
            let doc_root = doc.root();
            while let Some(node) = cur {
                if node == doc_root {
                    reached_root = true;
                }
                path.push(TargetKey::Node(node));
                let links = doc.links(node);
                let is_shadow = links.is_some_and(|l| l.kind == NodeKind::ShadowRoot);
                has_shadow |= is_shadow;
                if is_shadow && !composed {
                    break;
                }
                cur = links.and_then(|l| l.parent);
            }
            if reached_root {
                path.push(TargetKey::Window);
            }
        }
    }
    (path, has_shadow)
}

fn retarget_node(doc: &Document, target: NodeId, current: TargetKey) -> NodeId {
    let mut adjusted = target;
    while let Some(shadow) = doc.containing_shadow_root_id(adjusted) {
        let Some(host) = doc.shadow_root_data(shadow).map(|data| data.host) else {
            break;
        };
        let inside = match current {
            TargetKey::Node(node) => {
                node == shadow || doc.containing_shadow_root_id(node) == Some(shadow)
            }
            _ => false,
        };
        if inside {
            break;
        }
        adjusted = host;
    }
    adjusted
}

fn retargeted_target_value(vm: &mut Vm, target_key: TargetKey, current_key: TargetKey) -> Value {
    match target_key {
        TargetKey::Node(start) => {
            let adjusted = with_state(|s| retarget_node(&s.page.doc, start, current_key));
            target_key_value(vm, TargetKey::Node(adjusted))
        }
        other => target_key_value(vm, other),
    }
}

fn set_event_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event_val: Value,
    target_key: TargetKey,
    current_key: TargetKey,
) {
    let target = retargeted_target_value(vm, target_key, current_key);
    let _ = set_prop_named(vm, host, event_val, "target", target);
    let _ = set_prop_named(vm, host, event_val, "srcElement", target);
}

fn node_is_in_shadow_tree(node: NodeId) -> bool {
    with_state(|s| {
        let mut cur = Some(node);
        while let Some(id) = cur {
            let Some(links) = s.page.doc.links(id) else {
                return false;
            };
            if links.kind == NodeKind::ShadowRoot {
                return true;
            }
            cur = links.parent;
        }
        false
    })
}

fn set_current_event_for_key(_vm: &mut Vm, key: TargetKey, event_val: Value) {
    let value = match key {
        TargetKey::Node(node) => {
            if node_is_in_shadow_tree(node) {
                Value::UNDEFINED
            } else {
                event_val
            }
        }
        _ => event_val,
    };
    with_state_mut(|s| s.events.current_event = value);
}

pub(super) fn dispatch_event_core(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_key: TargetKey,
    target_val: Value,
    event_val: Value,
) -> Result<bool, JsError> {
    let event_obj = event_val
        .as_object()
        .ok_or_else(|| type_error("dispatchEvent requires an Event object"))?;
    if event_hidden_flag(vm, host, event_val, "__ks_dispatching") {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The event is already being dispatched.",
        ));
    }
    let type_value = get_prop_named(vm, host, event_val, "type")?;
    let event_type = value_to_string(vm, host, type_value)?;
    let bubbles = get_prop_bool(vm, host, event_val, "bubbles");
    let composed = get_prop_bool(vm, host, event_val, "composed");
    let kind = event_kind_string(vm, host, event_val);
    let (path, has_shadow) = with_state(|s| build_event_path(&s.page.doc, target_key, composed));

    set_hidden(vm, host, event_obj, "__ks_dispatching", Value::TRUE)?;
    let _ = set_prop_named(vm, host, event_val, "target", target_val);
    let _ = set_prop_named(vm, host, event_val, "srcElement", target_val);
    let mut path_values = Vec::with_capacity(path.len());
    for &key in &path {
        path_values.push(target_key_value(vm, key));
    }
    let path_array = make_js_array(vm, host, &path_values, None);
    let _ = set_hidden(vm, host, event_obj, "__ks_path", path_array);

    let is_click_mouse =
        event_type == "click" && matches!(kind.as_str(), "MouseEvent" | "PointerEvent");
    let activation_node: Option<NodeId> = if is_click_mouse {
        let mut found = None;
        for (index, &key) in path.iter().enumerate() {
            if index > 0 && !bubbles {
                break;
            }
            if let TargetKey::Node(node) = key
                && node_has_activation_behavior(node)
            {
                found = Some(node);
                break;
            }
        }
        found
    } else {
        None
    };

    let mut checkable_state: Option<(NodeId, bool, bool, Option<NodeId>)> = None;
    if let Some(node) = activation_node
        && is_checkable_node(node)
    {
        let was_checked = with_state(|s| s.page.input_checked(node));
        let is_radio = input_type_of_node(node) == "radio";
        let peer = if is_radio && !was_checked {
            find_checked_radio_peer(node, &node_attr(node, "name").unwrap_or_default())
        } else {
            None
        };
        with_state_mut(|s| {
            s.page
                .set_input_checked(node, if is_radio { true } else { !was_checked });
        });
        if let Some(peer_node) = peer {
            with_state_mut(|s| s.page.set_input_checked(peer_node, false));
        }
        checkable_state = Some((node, was_checked, is_radio, peer));
    }

    let previous_event = with_state_mut(|s| {
        let prev = s.events.current_event;
        s.events.current_event = event_val;
        prev
    });

    let mut stop_immediate = false;
    if path.len() > 1 {
        for &key in path.iter().skip(1).rev() {
            if event_stop_propagation_flag(vm, host, event_val) {
                break;
            }
            let current = target_key_value(vm, key);
            if has_shadow {
                set_event_target(vm, host, event_val, target_key, key);
            }
            let _ = set_prop_named(vm, host, event_val, "currentTarget", current);
            let _ = set_prop_named(vm, host, event_val, "eventPhase", Value::from_i32(1));
            set_current_event_for_key(vm, key, event_val);
            let (stop, _) =
                dispatch_invoke_pass(vm, host, key, &event_type, true, current, event_val);
            if stop {
                stop_immediate = true;
                break;
            }
        }
    }

    if !stop_immediate && !event_stop_propagation_flag(vm, host, event_val) {
        let current = target_val;
        let _ = set_prop_named(vm, host, event_val, "target", target_val);
        let _ = set_prop_named(vm, host, event_val, "srcElement", target_val);
        let _ = set_prop_named(vm, host, event_val, "currentTarget", current);
        let _ = set_prop_named(vm, host, event_val, "eventPhase", Value::from_i32(2));
        set_current_event_for_key(vm, target_key, event_val);
        let (stop_capture, _) =
            dispatch_invoke_pass(vm, host, target_key, &event_type, true, current, event_val);
        if stop_capture {
            stop_immediate = true;
        }
        if !stop_immediate && !event_stop_propagation_flag(vm, host, event_val) {
            ensure_inline_handler_from_attr(vm, host, target_key, &event_type);
            let (stop_bubble, listeners) =
                dispatch_invoke_pass(vm, host, target_key, &event_type, false, current, event_val);
            if stop_bubble {
                stop_immediate = true;
            }
            if !stop_immediate {
                invoke_inline_handler(
                    vm,
                    host,
                    target_val,
                    current,
                    event_val,
                    &event_type,
                    &listeners,
                );
            }
        }
    }

    if bubbles && !stop_immediate {
        for &key in path.iter().skip(1) {
            if event_stop_propagation_flag(vm, host, event_val) {
                break;
            }
            if matches!(event_type.as_str(), "submit" | "reset")
                && matches!(key, TargetKey::Node(node) if node_tag_lower(node) == "form")
            {
                break;
            }
            let current = target_key_value(vm, key);
            if has_shadow {
                set_event_target(vm, host, event_val, target_key, key);
            }
            let _ = set_prop_named(vm, host, event_val, "currentTarget", current);
            let _ = set_prop_named(vm, host, event_val, "eventPhase", Value::from_i32(3));
            set_current_event_for_key(vm, key, event_val);
            ensure_inline_handler_from_attr(vm, host, key, &event_type);
            let (stop, _) =
                dispatch_invoke_pass(vm, host, key, &event_type, false, current, event_val);
            if stop {
                break;
            }
        }
    }

    if has_shadow {
        let _ = set_prop_named(vm, host, event_val, "target", target_val);
        let _ = set_prop_named(vm, host, event_val, "srcElement", target_val);
    }
    let _ = set_prop_named(vm, host, event_val, "currentTarget", Value::NULL);
    let _ = set_prop_named(vm, host, event_val, "eventPhase", Value::from_i32(0));
    let empty_path = make_js_array(vm, host, &[], None);
    let _ = set_hidden(vm, host, event_obj, "__ks_path", empty_path);
    let _ = set_hidden(vm, host, event_obj, "__ks_dispatching", Value::FALSE);
    let _ = set_hidden(vm, host, event_obj, "__ks_stopPropagation", Value::FALSE);
    let _ = set_hidden(
        vm,
        host,
        event_obj,
        "__ks_stopImmediatePropagation",
        Value::FALSE,
    );
    with_state_mut(|s| s.events.current_event = previous_event);

    let prevented = get_prop_named(vm, host, event_val, "defaultPrevented")
        .map(|v| to_bool(vm, v))
        .unwrap_or(false);

    if let Some(node) = activation_node {
        if let Some((node, was_checked, is_radio, peer)) = checkable_state {
            if prevented {
                with_state_mut(|s| s.page.set_input_checked(node, was_checked));
                if is_radio && let Some(peer_node) = peer {
                    with_state_mut(|s| s.page.set_input_checked(peer_node, true));
                }
            } else if with_state(|s| s.page.is_connected(node)) {
                let input_event = create_event_obj(vm, host, "InputEvent", "input", true, false);
                let _ = set_prop_named(vm, host, input_event, "composed", Value::TRUE);
                let input_target = wrap_node_value(vm, node);
                let _ =
                    dispatch_event_core(vm, host, TargetKey::Node(node), input_target, input_event);
                let change_event = create_event_obj(vm, host, "Event", "change", true, false);
                let change_target = wrap_node_value(vm, node);
                let _ = dispatch_event_core(
                    vm,
                    host,
                    TargetKey::Node(node),
                    change_target,
                    change_event,
                );
            }
        } else if !prevented {
            let target_node = match target_key {
                TargetKey::Node(node) => Some(node),
                _ => None,
            };
            run_activation_behavior(vm, host, node, target_node);
        }
    }

    Ok(!prevented)
}

pub(super) fn dispatch_event_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event = arg(args, 0);
    let Some(event_obj) = event.as_object() else {
        return Err(type_error(
            "Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.",
        ));
    };
    let kind_value = get_hidden(vm, host, event_obj, "__ks_kind").unwrap_or(Value::UNDEFINED);
    if kind_value.is_undefined() {
        return Err(type_error(
            "Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.",
        ));
    }
    if event_hidden_flag(vm, host, event, "__ks_dispatching") {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The event is already being dispatched.",
        ));
    }
    if !event_hidden_flag(vm, host, event, "__ks_initialized") {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The event is not initialized.",
        ));
    }
    let current = get_prop_named(vm, host, event, "currentTarget")?;
    if !current.is_nullish() && !current.is_undefined() {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The event is already being dispatched.",
        ));
    }
    let Some(key) = target_key_for_value(vm, this) else {
        return Ok(Value::TRUE);
    };
    let _ = set_prop_named(vm, host, event, "isTrusted", Value::FALSE);
    let ok = dispatch_event_core(vm, host, key, this, event)?;
    Ok(bool_val(ok))
}

pub(super) fn dispatch_event_local(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    key: TargetKey,
    _target_obj: Option<ObjectId>,
    target_val: Value,
    event: Value,
) -> Result<bool, JsError> {
    dispatch_event_core(vm, host, key, target_val, event)
}

pub(super) fn dispatch_window_event_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
) -> Result<bool, JsError> {
    let global = global_object_value(vm);
    dispatch_event_local(
        vm,
        host,
        TargetKey::Window,
        global.as_object(),
        global,
        event,
    )
}

pub(super) fn dispatch_object_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    event: Value,
) -> Result<bool, JsError> {
    dispatch_event_local(
        vm,
        host,
        TargetKey::Object(obj),
        Some(obj),
        Value::from_object(obj),
        event,
    )
}
