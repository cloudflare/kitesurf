// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! EventTarget listener bookkeeping and capture/target/bubble event dispatch.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::events::{EventRegistry, TargetKey, event_category_bit, invoke_listener};
use crate::state::{
    WaveWindState, install_ctor, install_method, make_js_array, type_error, with_state,
    with_state_mut,
};

use super::helpers::{arg, arg_str, bool_of, get_prop, get_prop_bool, set_prop, str_of, wrap_node};
use super::install::DomProtos;

pub(super) fn target_key_for(vm: &Vm, this: Value) -> Option<TargetKey> {
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        return Some(TargetKey::Node(node));
    }
    let id = this.as_object()?;
    if vm.global_object == Some(id) {
        return Some(TargetKey::Window);
    }
    Some(TargetKey::Object(id))
}

pub(super) fn listener_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> (bool, bool, bool, Value) {
    if value.is_object() {
        let capture = get_prop_bool(vm, host, value, "capture");
        let once = get_prop_bool(vm, host, value, "once");
        let passive = get_prop_bool(vm, host, value, "passive");
        let signal = get_prop(vm, host, value, "signal").unwrap_or(Value::UNDEFINED);
        (capture, once, passive, signal)
    } else {
        (bool_of(vm, value), false, false, Value::UNDEFINED)
    }
}

pub(super) fn et_add_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(key) = target_key_for(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let event_type = arg_str(vm, host, args, 0);
    if event_type.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let callback = arg(args, 1);
    if callback.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    if !callback.is_object() && !wind::vm::is_callable(vm, callback) {
        return Ok(Value::UNDEFINED);
    }
    let options = arg(args, 2);
    let (capture, once, passive, signal) = listener_options(vm, host, options);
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

pub(super) fn et_remove_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(key) = target_key_for(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let event_type = arg_str(vm, host, args, 0);
    let callback = arg(args, 1);
    let options = arg(args, 2);
    let capture = if options.is_object() {
        get_prop_bool(vm, host, options, "capture")
    } else {
        bool_of(vm, options)
    };
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events.remove_listener(key, atom, callback, capture);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn et_dispatch_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event = arg(args, 0);
    if !event.is_object() {
        return Err(type_error(
            "Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.",
        ));
    }
    let Some(key) = target_key_for(vm, this) else {
        return Ok(Value::TRUE);
    };
    let ok = dispatch_event_on(vm, host, key, this, event)?;
    Ok(if ok { Value::TRUE } else { Value::FALSE })
}

pub(super) fn event_flag(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
    names: &[&str],
) -> bool {
    for name in names {
        if let Ok(v) = get_prop(vm, host, event, name)
            && !v.is_undefined()
            && bool_of(vm, v)
        {
            return true;
        }
    }
    false
}

pub(super) fn event_stop_propagation(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
) -> bool {
    event_flag(
        vm,
        host,
        event,
        &[
            "_stopPropagation",
            "__stopPropagation",
            "__ks_stopPropagation",
            "cancelBubble",
        ],
    )
}

pub(super) fn event_stop_immediate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
) -> bool {
    event_flag(
        vm,
        host,
        event,
        &[
            "_stopImmediatePropagation",
            "__stopImmediatePropagation",
            "__ks_stopImmediatePropagation",
        ],
    )
}

pub(super) fn event_default_prevented(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
) -> bool {
    event_flag(
        vm,
        host,
        event,
        &[
            "defaultPrevented",
            "_defaultPrevented",
            "__defaultPrevented",
            "__ks_defaultPrevented",
        ],
    )
}

pub(super) fn event_type_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> String {
    match get_prop(vm, host, event, "type") {
        Ok(v) if !v.is_undefined() => str_of(vm, host, v),
        _ => String::new(),
    }
}

pub(super) fn event_bubbles(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> bool {
    match get_prop(vm, host, event, "bubbles") {
        Ok(v) if !v.is_undefined() => bool_of(vm, v),
        _ => false,
    }
}

pub(super) fn target_key_value(vm: &mut Vm, key: TargetKey) -> Value {
    match key {
        TargetKey::Window => vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object),
        TargetKey::Node(node) => wrap_node(vm, node),
        TargetKey::Object(id) => Value::from_object(id),
    }
}

pub(super) fn set_event_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
    name: &str,
    value: Value,
) {
    let _ = set_prop(vm, host, event, name, value);
}

/// Dispatches `event_val` on `target_val` with full capture -> target -> bubble propagation.
/// Returns `Ok(true)` when the event was not canceled, `Ok(false)` when `preventDefault` won.
pub fn dispatch_event_on(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_key: TargetKey,
    target_val: Value,
    event_val: Value,
) -> Result<bool, JsError> {
    if !event_val.is_object() {
        return Err(type_error("dispatchEvent requires an Event object"));
    }
    let event_type = event_type_string(vm, host, event_val);
    let bubbles = event_bubbles(vm, host, event_val);
    let atom = vm.intern(&event_type);
    let cat_bit = event_category_bit(&event_type);

    let path = with_state(|s| EventRegistry::build_path(&s.page.doc, target_key));

    let previous_event = with_state(|s| s.events.current_event);
    with_state_mut(|s| s.events.current_event = event_val);

    set_event_field(vm, host, event_val, "target", target_val);
    set_event_field(vm, host, event_val, "srcElement", target_val);
    {
        let mut path_values = Vec::with_capacity(path.len());
        for &key in &path {
            path_values.push(target_key_value(vm, key));
        }
        let path_array = make_js_array(vm, host, &path_values, None);
        set_event_field(vm, host, event_val, "__ks_path", path_array);
    }

    let mut stop_immediate = false;

    // Capture phase: outermost ancestor down to the target's parent.
    if path.len() > 1 && !event_stop_propagation(vm, host, event_val) {
        for &key in path.iter().skip(1).rev() {
            if event_stop_propagation(vm, host, event_val) {
                break;
            }
            let current = target_key_value(vm, key);
            set_event_field(vm, host, event_val, "currentTarget", current);
            set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(1));
            let listeners =
                with_state_mut(|s| s.events.take_matching(key, atom, cat_bit, true, false));
            for listener in listeners {
                if event_stop_immediate(vm, host, event_val) {
                    stop_immediate = true;
                    break;
                }
                if let Err(err) = invoke_listener(vm, host, listener, current, event_val) {
                    with_state_mut(|s| s.errors.push(format!("{err:?}")));
                }
            }
            if stop_immediate {
                break;
            }
        }
    }

    // At-target phase.
    if !stop_immediate {
        let current = target_val;
        set_event_field(vm, host, event_val, "currentTarget", current);
        set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(2));
        let on_name = format!("on{event_type}");
        let pre_handler = get_prop(vm, host, target_val, &on_name)
            .ok()
            .filter(|h| wind::vm::is_callable(vm, *h));
        let listeners = with_state_mut(|s| {
            s.events
                .take_matching(target_key, atom, cat_bit, false, true)
        });
        for listener in &listeners {
            if event_stop_immediate(vm, host, event_val) {
                stop_immediate = true;
                break;
            }
            if let Err(err) = invoke_listener(vm, host, *listener, current, event_val) {
                with_state_mut(|s| s.errors.push(format!("{err:?}")));
            }
        }
        if !stop_immediate {
            // Own `on<type>` handler properties (e.g. `window.onload = fn`) are not registered
            // through `addEventListener`; snapshot before the loop so a handler reassigned during
            // dispatch is not invoked on the same event.
            if let Some(handler) = pre_handler
                && !listeners.contains(&handler)
                && let Err(err) = invoke_listener(vm, host, handler, target_val, event_val)
            {
                with_state_mut(|s| s.errors.push(format!("{err:?}")));
            }
        }
    }

    // Bubble phase: parent up to Window.
    if bubbles && !stop_immediate && !event_stop_propagation(vm, host, event_val) {
        for &key in path.iter().skip(1) {
            if event_stop_propagation(vm, host, event_val) {
                break;
            }
            let current = target_key_value(vm, key);
            set_event_field(vm, host, event_val, "currentTarget", current);
            set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(3));
            let listeners =
                with_state_mut(|s| s.events.take_matching(key, atom, cat_bit, false, false));
            for listener in listeners {
                if event_stop_immediate(vm, host, event_val) {
                    stop_immediate = true;
                    break;
                }
                if let Err(err) = invoke_listener(vm, host, listener, current, event_val) {
                    with_state_mut(|s| s.errors.push(format!("{err:?}")));
                }
            }
            if stop_immediate {
                break;
            }
        }
    }

    set_event_field(vm, host, event_val, "currentTarget", Value::NULL);
    set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(0));

    with_state_mut(|s| s.events.current_event = previous_event);

    Ok(!event_default_prevented(vm, host, event_val))
}

pub(super) fn et_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = with_state(|s| s.protos.event_target);
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(_vm.intrinsics.object_proto);
    let id = _vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    Ok(Value::from_object(id))
}

pub(super) fn dispatch_simple_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> bool {
    let event =
        crate::web_apis::create_event_obj(vm, host, "Event", event_type, bubbles, cancelable);
    let target_val = wrap_node(vm, node);
    dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event).unwrap_or(true)
}

pub(super) fn install_event_target_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    // ---- EventTarget ----
    install_method(
        vm,
        host,
        protos.event_target,
        "addEventListener",
        et_add_event_listener,
    );
    install_method(
        vm,
        host,
        protos.event_target,
        "removeEventListener",
        et_remove_event_listener,
    );
    install_method(
        vm,
        host,
        protos.event_target,
        "dispatchEvent",
        et_dispatch_event,
    );
    install_ctor(vm, host, "EventTarget", protos.event_target, et_ctor);
}
