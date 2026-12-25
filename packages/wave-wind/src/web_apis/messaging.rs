// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `MessageChannel`, `MessagePort` and `BroadcastChannel` bindings.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, set_element};

use crate::state::{install_data, make_js_array, make_proto, with_state, with_state_mut};
use crate::wind_interface;

use super::helpers::{
    arg, arg_string, array_len, define_hidden, define_prop, define_str_prop, get_hidden,
    get_prop_named, global_object_id, illegal_constructor, new_object_with_proto, proto_of_global,
    registry_get, registry_set, set_hidden, set_prop_named, str_value, this_obj, to_bool,
    value_to_string,
};
use super::event_init::create_event_obj;
use super::event_dispatch::{dispatch_object_event, dispatch_window_event_value};
use super::timers::timer_schedule;

// ---------------------------------------------------------------------------
// MessageChannel, MessagePort, BroadcastChannel
// ---------------------------------------------------------------------------

pub(super) fn message_port_deliver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target_val = arg(args, 0);
    let data = arg(args, 1);
    let Some(target_id) = target_val.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let closed = get_hidden(vm, host, target_id, "__ks_closed")?;
    if to_bool(vm, closed) {
        return Ok(Value::UNDEFINED);
    }
    let event = create_event_obj(vm, host, "MessageEvent", "message", false, false);
    let _ = set_prop_named(vm, host, event, "data", data);
    let origin_text = with_state(|s| s.url.origin().ascii_serialization());
    let origin_val = str_value(vm, &origin_text);
    let _ = set_prop_named(vm, host, event, "origin", origin_val);
    let _ = dispatch_object_event(vm, host, target_id, event);
    Ok(Value::UNDEFINED)
}

pub(super) fn window_deliver_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = arg(args, 0);
    let origin_text = arg_string(vm, host, args, 1).unwrap_or_default();
    let event = create_event_obj(vm, host, "MessageEvent", "message", false, false);
    let _ = set_prop_named(vm, host, event, "data", data);
    let origin_val = str_value(vm, &origin_text);
    let _ = set_prop_named(vm, host, event, "origin", origin_val);
    let _ = dispatch_window_event_value(vm, host, event);
    Ok(Value::UNDEFINED)
}

pub(super) fn new_message_port(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "MessagePort")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "onmessage", Value::NULL);
    define_prop(vm, host, obj, "onmessageerror", Value::NULL);
    define_hidden(vm, host, obj, "__ks_peer", Value::NULL);
    define_hidden(vm, host, obj, "__ks_closed", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_started", Value::FALSE);
    Ok(obj)
}

pub(super) fn message_port_post_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let closed = get_hidden(vm, host, obj, "__ks_closed")?;
    if to_bool(vm, closed) {
        return Ok(Value::UNDEFINED);
    }
    let peer = get_hidden(vm, host, obj, "__ks_peer")?;
    if !peer.is_object() {
        return Ok(Value::UNDEFINED);
    }
    let data = arg(args, 0);
    let deliver = registry_get(vm, host, "portDeliver")?;
    let _ = timer_schedule(vm, 0.0, None, deliver, vec![peer, data], false);
    Ok(Value::UNDEFINED)
}

pub(super) fn message_port_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_started", Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn message_port_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_closed", Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn message_channel_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "MessageChannel")?;
    let obj = new_object_with_proto(vm, proto);
    let port1 = new_message_port(vm, host)?;
    let port2 = new_message_port(vm, host)?;
    set_hidden(vm, host, port1, "__ks_peer", Value::from_object(port2))?;
    set_hidden(vm, host, port2, "__ks_peer", Value::from_object(port1))?;
    define_prop(vm, host, obj, "port1", Value::from_object(port1));
    define_prop(vm, host, obj, "port2", Value::from_object(port2));
    Ok(Value::from_object(obj))
}

wind_interface! {
    fn install_message_port_proto(vm, host, proto) {
        ctor "MessagePort" => illegal_constructor;
        method "postMessage" => message_port_post_message;
        method "start" => message_port_start;
        method "close" => message_port_close;
    }
}

wind_interface! {
    fn install_message_channel_proto(vm, host, proto) {
        ctor "MessageChannel" => message_channel_ctor;
    }
}

pub(super) fn install_message_channel(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let port_proto = make_proto(vm, parent);
    with_state_mut(|s| s.protos.message_port = Some(port_proto));
    install_message_port_proto(vm, host, port_proto);

    let channel_proto = make_proto(vm, None);
    install_message_channel_proto(vm, host, channel_proto);

    let deliver = {
        let __a = vm.intern("__ks_portDeliver");
        vm.register_native(__a, message_port_deliver)
    };
    let _ = registry_set(vm, host, "portDeliver", deliver);
    let window_deliver = {
        let __a = vm.intern("__ks_windowDeliver");
        vm.register_native(__a, window_deliver_message)
    };
    let _ = registry_set(vm, host, "windowDeliver", window_deliver);
}

pub(super) fn bc_channels(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    create: bool,
) -> Result<Option<Value>, JsError> {
    let global = global_object_id(vm);
    let existing = get_hidden(vm, host, global, "__ks_bc_channels")?;
    if existing.is_object() {
        return Ok(Some(existing));
    }
    if !create {
        return Ok(None);
    }
    let array = make_js_array(vm, host, &[], None);
    install_data(
        vm,
        host,
        global,
        "__ks_bc_channels",
        array,
        true,
        false,
        true,
    );
    Ok(Some(array))
}

pub(super) fn broadcast_channel_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let proto = proto_of_global(vm, host, "BroadcastChannel")?;
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "name", &name);
    define_prop(vm, host, obj, "onmessage", Value::NULL);
    define_prop(vm, host, obj, "onmessageerror", Value::NULL);
    define_hidden(vm, host, obj, "__ks_closed", Value::FALSE);
    if let Some(array) = bc_channels(vm, host, true)? {
        let len = array_len(vm, host, array);
        set_element(
            vm,
            host,
            array,
            Value::from_i32(len as i32),
            Value::from_object(obj),
            false,
        )?;
    }
    Ok(Value::from_object(obj))
}

pub(super) fn broadcast_channel_post_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let closed = get_hidden(vm, host, obj, "__ks_closed")?;
    if to_bool(vm, closed) {
        return Ok(Value::UNDEFINED);
    }
    let name = get_prop_named(vm, host, this, "name")
        .map(|v| value_to_string(vm, host, v).unwrap_or_default())
        .unwrap_or_default();
    let data = arg(args, 0);
    let Some(array) = bc_channels(vm, host, false)? else {
        return Ok(Value::UNDEFINED);
    };
    let len = array_len(vm, host, array);
    let deliver = registry_get(vm, host, "portDeliver")?;
    for i in 0..len {
        let target = get_element(vm, host, array, Value::from_i32(i as i32))?;
        let Some(target_id) = target.as_object() else {
            continue;
        };
        if target_id == obj {
            continue;
        }
        let closed = get_hidden(vm, host, target_id, "__ks_closed")?;
        if to_bool(vm, closed) {
            continue;
        }
        let target_name = get_prop_named(vm, host, target, "name")
            .map(|v| value_to_string(vm, host, v).unwrap_or_default())
            .unwrap_or_default();
        if target_name != name {
            continue;
        }
        let _ = timer_schedule(vm, 0.0, None, deliver, vec![target, data], false);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn broadcast_channel_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_closed", Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

wind_interface! {
    fn install_broadcast_channel_proto(vm, host, proto) {
        ctor "BroadcastChannel" => broadcast_channel_ctor;
        method "postMessage" => broadcast_channel_post_message;
        method "close" => broadcast_channel_close;
    }
}

pub(super) fn install_broadcast_channel(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    install_broadcast_channel_proto(vm, host, proto);
}
