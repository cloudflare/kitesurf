// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `MessageChannel`, `MessagePort` and `BroadcastChannel` bindings.

use rustc_hash::FxHashMap;
use url::Url;
use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{
    Vm, get_element, get_property, is_callable, own_property_keys, set_element, set_property,
};

use crate::events::TargetKey;
use crate::state::{
    install_accessor, install_data, make_js_array, make_proto, type_error, with_state,
    with_state_mut,
};
use crate::wind_interface;

use super::encoding::{make_uint8_array, read_bytes_value};
use super::dom_exception::throw_dom_exception;
use super::helpers::{
    arg, arg_string, array_len, define_hidden, define_prop, define_str_prop, get_hidden,
    get_hidden_string, get_prop_named, global_object_id, global_object_value, global_value,
    illegal_constructor, new_object_with_proto, proto_of_global, registry_get, registry_set,
    set_hidden, set_prop_named, str_value, this_obj, to_bool, unwrap_node_arg, value_to_string,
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
    if port_is_inactive(vm, host, target_id)? {
        return Ok(Value::UNDEFINED);
    }
    let origin_text = message_origin(vm, host, args, 3);
    let origin_val = str_value(vm, &origin_text);
    let ports = event_ports(vm, host, args, 2)?;
    dispatch_port_message(vm, host, target_id, data, origin_val, ports)?;
    Ok(Value::UNDEFINED)
}

fn dispatch_port_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_id: ObjectId,
    data: Value,
    origin_val: Value,
    ports: Value,
) -> Result<(), JsError> {
    let ports_value = if ports.is_object() {
        ports
    } else {
        frozen_ports(vm, host, &[])?
    };
    let event = create_event_obj(vm, host, "MessageEvent", "message", false, false);
    let _ = set_prop_named(vm, host, event, "data", data);
    let _ = set_prop_named(vm, host, event, "origin", origin_val);
    let _ = set_prop_named(vm, host, event, "ports", ports_value);
    let _ = set_prop_named(vm, host, event, "source", Value::NULL);
    let _ = dispatch_object_event(vm, host, target_id, event);
    Ok(())
}

pub(super) fn window_deliver_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = arg(args, 0);
    let origin_text = message_origin(vm, host, args, 1);
    let event = create_event_obj(vm, host, "MessageEvent", "message", false, false);
    let _ = set_prop_named(vm, host, event, "data", data);
    let origin_val = str_value(vm, &origin_text);
    let _ = set_prop_named(vm, host, event, "origin", origin_val);
    let ports = event_ports(vm, host, args, 2)?;
    let _ = set_prop_named(vm, host, event, "ports", ports);
    if let Some(source) = args.get(3).copied().filter(|value| value.is_object()) {
        let _ = set_prop_named(vm, host, event, "source", source);
    }
    let _ = dispatch_window_event_value(vm, host, event);
    Ok(Value::UNDEFINED)
}

fn document_origin() -> String {
    with_state(|s| s.url.origin().ascii_serialization())
}

fn message_origin(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> String {
    if args.len() > index && !arg(args, index).is_undefined() {
        return arg_string(vm, host, args, index).unwrap_or_default();
    }
    document_origin()
}

fn event_ports(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<Value, JsError> {
    let existing = args.get(index).copied();
    if let Some(value) = existing
        && value.is_object()
    {
        return Ok(value);
    }
    frozen_ports(vm, host, &[])
}

fn frozen_ports(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: &[Value],
) -> Result<Value, JsError> {
    let array = make_js_array(vm, host, items, None);
    let object_ctor = global_value(vm, "Object");
    if object_ctor.is_object() {
        let freeze = get_prop_named(vm, host, object_ctor, "freeze")?;
        if is_callable(vm, freeze) {
            let _ = vm.call_value(freeze, object_ctor, &[array], host);
        }
    }
    Ok(array)
}

fn port_is_inactive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
) -> Result<bool, JsError> {
    let closed = get_hidden(vm, host, id, "__ks_closed")?;
    if to_bool(vm, closed) {
        return Ok(true);
    }
    let detached = get_hidden(vm, host, id, "__ks_detached").unwrap_or(Value::FALSE);
    Ok(to_bool(vm, detached))
}

fn port_queue_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Value, JsError> {
    let queue = get_hidden(vm, host, obj, "__ks_queue")?;
    if queue.is_object() {
        return Ok(queue);
    }
    let fresh = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_queue", fresh)?;
    Ok(fresh)
}

fn port_queue_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<usize, JsError> {
    let queue = port_queue_value(vm, host, obj)?;
    Ok(array_len(vm, host, queue))
}

fn port_queue_push(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    entry: Value,
) -> Result<(), JsError> {
    let queue = port_queue_value(vm, host, obj)?;
    let len = array_len(vm, host, queue) as i32;
    set_element(vm, host, queue, Value::from_i32(len), entry, false)?;
    Ok(())
}

fn port_queue_take_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<Value>, JsError> {
    let queue = port_queue_value(vm, host, obj)?;
    let len = array_len(vm, host, queue);
    if len == 0 {
        return Ok(Vec::new());
    }
    let empty = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_queue", empty)?;
    let mut entries = Vec::with_capacity(len);
    for index in 0..len {
        entries.push(get_element(vm, host, queue, Value::from_i32(index as i32))?);
    }
    Ok(entries)
}

fn port_schedule_flush(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<(), JsError> {
    let callback = registry_get(vm, host, "portFlush")?;
    if is_callable(vm, callback) {
        let _ = timer_schedule(
            vm,
            0.0,
            None,
            callback,
            vec![Value::from_object(obj)],
            false,
        );
    }
    Ok(())
}

fn port_enable(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> Result<(), JsError> {
    if port_is_inactive(vm, host, obj)? {
        return Ok(());
    }
    let started = get_hidden(vm, host, obj, "__ks_started").unwrap_or(Value::FALSE);
    if to_bool(vm, started) {
        return Ok(());
    }
    set_hidden(vm, host, obj, "__ks_started", Value::TRUE)?;
    if port_queue_length(vm, host, obj)? > 0 {
        port_schedule_flush(vm, host, obj)?;
    }
    Ok(())
}

fn port_enqueue(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    data: Value,
    ports: Value,
    origin: Value,
) -> Result<(), JsError> {
    if port_is_inactive(vm, host, obj)? {
        return Ok(());
    }
    let entry = new_object_with_proto(vm, vm.intrinsics.object_proto);
    let entry_val = Value::from_object(entry);
    set_prop_named(vm, host, entry_val, "data", data)?;
    set_prop_named(vm, host, entry_val, "ports", ports)?;
    set_prop_named(vm, host, entry_val, "origin", origin)?;
    port_queue_push(vm, host, obj, entry_val)?;
    let started = get_hidden(vm, host, obj, "__ks_started").unwrap_or(Value::FALSE);
    if to_bool(vm, started) {
        port_schedule_flush(vm, host, obj)?;
    }
    Ok(())
}

fn port_onmessage_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let handler = get_hidden(vm, host, obj, "__ks_onmessage")?;
    if handler.is_nullish() {
        return Ok(Value::NULL);
    }
    Ok(handler)
}

fn port_onmessage_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = arg(args, 0);
    let callable = is_callable(vm, value);
    let handler = if callable { value } else { Value::NULL };
    set_hidden(vm, host, obj, "__ks_onmessage", handler)?;
    let atom = vm.intern("message");
    with_state_mut(|s| {
        s.events
            .set_inline_handler(TargetKey::Object(obj), atom, handler);
    });
    if callable {
        port_enable(vm, host, obj)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn new_message_port(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "MessagePort")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "onmessageerror", Value::NULL);
    define_hidden(vm, host, obj, "__ks_port", Value::TRUE);
    define_hidden(vm, host, obj, "__ks_peer", Value::NULL);
    define_hidden(vm, host, obj, "__ks_closed", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_detached", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_started", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_onmessage", Value::NULL);
    let queue = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_queue", queue);
    Ok(obj)
}

pub(super) fn message_port_flush(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target_val = arg(args, 0);
    let Some(target_id) = target_val.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    if port_is_inactive(vm, host, target_id)? {
        return Ok(Value::UNDEFINED);
    }
    let started = get_hidden(vm, host, target_id, "__ks_started").unwrap_or(Value::FALSE);
    if !to_bool(vm, started) {
        return Ok(Value::UNDEFINED);
    }
    let entries = port_queue_take_all(vm, host, target_id)?;
    for entry in entries {
        if port_is_inactive(vm, host, target_id)? {
            break;
        }
        if entry.as_object().is_none() {
            continue;
        }
        let data = get_prop_named(vm, host, entry, "data").unwrap_or(Value::NULL);
        let ports = get_prop_named(vm, host, entry, "ports").unwrap_or(Value::NULL);
        let origin = get_prop_named(vm, host, entry, "origin").unwrap_or(Value::NULL);
        dispatch_port_message(vm, host, target_id, data, origin, ports)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn message_port_post_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'postMessage' on 'MessagePort': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    let data = arg(args, 0);
    let transfer_items = message_transfer_items(vm, host, arg(args, 1))?;
    let transfer_ids = validate_transfer_items(vm, host, &transfer_items)?;
    if transfer_ids.contains(&obj) {
        return Err(data_clone_error(
            vm,
            host,
            "MessagePort is the source port and cannot be transferred.",
        ));
    }
    let plan = prepare_transfer(vm, host, &transfer_ids)?;
    let mut seen = FxHashMap::default();
    let cloned = clone_message_value(vm, host, data, &mut seen, &plan.replacements)?;
    finalize_transfer(vm, host, &plan)?;
    if port_is_inactive(vm, host, obj)? {
        return Ok(Value::UNDEFINED);
    }
    let ports = frozen_ports(vm, host, &plan.port_values)?;
    let peer = get_hidden(vm, host, obj, "__ks_peer")?;
    let Some(peer_id) = peer.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let origin = str_value(vm, "");
    port_enqueue(vm, host, peer_id, cloned, ports, origin)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn message_port_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    port_enable(vm, host, obj)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn message_port_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let closed = get_hidden(vm, host, obj, "__ks_closed").unwrap_or(Value::FALSE);
    if to_bool(vm, closed) {
        return Ok(Value::UNDEFINED);
    }
    set_hidden(vm, host, obj, "__ks_closed", Value::TRUE)?;
    set_hidden(vm, host, obj, "__ks_detached", Value::TRUE)?;
    set_hidden(vm, host, obj, "__ks_started", Value::FALSE)?;
    let empty = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_queue", empty)?;
    let peer = get_hidden(vm, host, obj, "__ks_peer")?;
    set_hidden(vm, host, obj, "__ks_peer", Value::NULL)?;
    if let Some(peer_id) = peer.as_object() {
        let peer_closed = get_hidden(vm, host, peer_id, "__ks_closed").unwrap_or(Value::FALSE);
        if !to_bool(vm, peer_closed) {
            set_hidden(vm, host, peer_id, "__ks_peer", Value::NULL)?;
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn post_window_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.",
        ));
    }
    let data = arg(args, 0);
    let (target_text, transfer_value) = window_message_arguments(vm, host, args)?;
    let transfer_items = match transfer_value {
        Some(value) => transfer_sequence(vm, host, value)?,
        None => Vec::new(),
    };
    let caller_origin = document_origin();
    if !target_origin_allows(vm, host, this, &target_text, &caller_origin)? {
        return Ok(Value::UNDEFINED);
    }
    let transfer_ids = validate_transfer_items(vm, host, &transfer_items)?;
    let plan = prepare_transfer(vm, host, &transfer_ids)?;
    let mut seen = FxHashMap::default();
    let cloned = clone_message_value(vm, host, data, &mut seen, &plan.replacements)?;
    finalize_transfer(vm, host, &plan)?;
    let ports = frozen_ports(vm, host, &plan.port_values)?;
    let origin_val = str_value(vm, &caller_origin);
    let source = global_object_value(vm);
    let deliver = registry_get(vm, host, "windowDeliver")?;
    let _ = timer_schedule(
        vm,
        0.0,
        None,
        deliver,
        vec![cloned, origin_val, ports, source],
        false,
    );
    Ok(Value::UNDEFINED)
}

fn window_message_arguments(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<(String, Option<Value>), JsError> {
    let second = args.get(1).copied();
    let options_overload = args.len() <= 2
        && second.is_none_or(|value| value.is_object() || value.is_null() || value.is_undefined());
    if !options_overload {
        let target = value_to_string(vm, host, arg(args, 1))?;
        let transfer = args.get(2).copied().filter(|value| !value.is_undefined());
        return Ok((target, transfer));
    }
    let options = second.unwrap_or(Value::UNDEFINED);
    if !options.is_object() {
        return Ok(("/".to_owned(), None));
    }
    let target_val = get_prop_named(vm, host, options, "targetOrigin")?;
    let target = if target_val.is_undefined() {
        "/".to_owned()
    } else {
        value_to_string(vm, host, target_val)?
    };
    let transfer_val = get_prop_named(vm, host, options, "transfer")?;
    let transfer = if transfer_val.is_undefined() {
        None
    } else {
        Some(transfer_val)
    };
    Ok((target, transfer))
}

fn target_origin_allows(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    target: &str,
    caller_origin: &str,
) -> Result<bool, JsError> {
    if target == "*" {
        return Ok(true);
    }
    let target_window = target_window_origin(vm, host, this);
    if target == "/" {
        return Ok(target_window == caller_origin);
    }
    let Ok(parsed) = Url::parse(target) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Failed to execute 'postMessage' on 'Window': The provided targetOrigin cannot be resolved.",
        ));
    };
    Ok(parsed.origin().ascii_serialization() == target_window)
}

fn target_window_origin(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> String {
    if let Some(origin) = iframe_window_origin(vm, host, this) {
        return origin;
    }
    document_origin()
}

fn iframe_window_origin(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> Option<String> {
    if !this.is_object() {
        return None;
    }
    let host_el = get_prop_named(vm, host, this, "__ks_iframe_host").ok()?;
    if !host_el.is_object() {
        return None;
    }
    let node = unwrap_node_arg(vm, host_el).ok()?;
    let record = crate::cdp::frames::lookup_owner_dom(node.raw())?;
    if !record.cross_origin {
        return None;
    }
    let url = Url::parse(&record.url).ok()?;
    Some(url.origin().ascii_serialization())
}

fn is_message_port(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
) -> Result<bool, JsError> {
    let marker = get_hidden(vm, host, id, "__ks_port").unwrap_or(Value::FALSE);
    Ok(to_bool(vm, marker))
}

fn sequence_values_required(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<Value>, JsError> {
    if !value.is_object() {
        return Err(type_error(
            "The provided value cannot be converted to a sequence.",
        ));
    }
    let symbol = global_value(vm, "Symbol");
    if !symbol.is_object() {
        return Err(type_error("The provided value is not iterable."));
    }
    let iterator_key = get_prop_named(vm, host, symbol, "iterator")?;
    let iter_fn = get_element(vm, host, value, iterator_key)?;
    if !is_callable(vm, iter_fn) {
        return Err(type_error("The provided value is not iterable."));
    }
    let iterator = vm.call_value(iter_fn, value, &[], host)?;
    if !iterator.is_object() {
        return Err(type_error("The iterator is not an object."));
    }
    let next_fn = get_prop_named(vm, host, iterator, "next")?;
    if !is_callable(vm, next_fn) {
        return Err(type_error("The iterator has no callable next method."));
    }
    let mut out = Vec::new();
    loop {
        let step = vm.call_value(next_fn, iterator, &[], host)?;
        if !step.is_object() {
            return Err(type_error("The iterator result is not an object."));
        }
        let done = get_prop_named(vm, host, step, "done")?;
        if to_bool(vm, done) {
            break;
        }
        out.push(get_prop_named(vm, host, step, "value")?);
    }
    Ok(out)
}

fn transfer_sequence(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<Value>, JsError> {
    if value.is_undefined() {
        return Ok(Vec::new());
    }
    let items = sequence_values_required(vm, host, value)?;
    for &item in &items {
        if !item.is_object() {
            return Err(type_error("Transfer list entries must be objects."));
        }
    }
    Ok(items)
}

fn message_transfer_items(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    second: Value,
) -> Result<Vec<Value>, JsError> {
    if second.is_undefined() {
        return Ok(Vec::new());
    }
    if !second.is_object() {
        return transfer_sequence(vm, host, second);
    }
    let symbol = global_value(vm, "Symbol");
    if symbol.is_object() {
        let iterator_key = get_prop_named(vm, host, symbol, "iterator")?;
        if !iterator_key.is_undefined() {
            let iter_fn = get_element(vm, host, second, iterator_key)?;
            if is_callable(vm, iter_fn) {
                return transfer_sequence(vm, host, second);
            }
        }
    }
    let transfer = get_prop_named(vm, host, second, "transfer")?;
    if transfer.is_undefined() {
        return Ok(Vec::new());
    }
    transfer_sequence(vm, host, transfer)
}

fn validate_transfer_items(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: &[Value],
) -> Result<Vec<ObjectId>, JsError> {
    let mut seen: Vec<ObjectId> = Vec::new();
    let mut ids = Vec::with_capacity(items.len());
    for &item in items {
        let Some(id) = item.as_object() else {
            return Err(type_error("Transfer list entries must be objects."));
        };
        if seen.contains(&id) {
            return Err(data_clone_error(
                vm,
                host,
                "Duplicate transferable in transfer list.",
            ));
        }
        if is_message_port(vm, host, id)? {
            let detached = get_hidden(vm, host, id, "__ks_detached").unwrap_or(Value::FALSE);
            if to_bool(vm, detached) {
                return Err(data_clone_error(
                    vm,
                    host,
                    "MessagePort is already detached.",
                ));
            }
        } else if vm.heap.kind_of(id) == ObjectKind::ArrayBuffer {
            let detached = get_prop_named(vm, host, item, "detached")?;
            if to_bool(vm, detached) {
                return Err(data_clone_error(
                    vm,
                    host,
                    "ArrayBuffer is already detached.",
                ));
            }
        } else {
            return Err(data_clone_error(vm, host, "Value is not transferable."));
        }
        seen.push(id);
        ids.push(id);
    }
    Ok(ids)
}

fn data_clone_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, message: &str) -> JsError {
    throw_dom_exception(vm, host, "DataCloneError", message)
}

struct PreparedTransfer {
    replacements: FxHashMap<u32, Value>,
    port_pairs: Vec<(ObjectId, ObjectId)>,
    port_values: Vec<Value>,
    array_buffers: Vec<Value>,
}

fn prepare_transfer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ids: &[ObjectId],
) -> Result<PreparedTransfer, JsError> {
    let mut plan = PreparedTransfer {
        replacements: FxHashMap::default(),
        port_pairs: Vec::new(),
        port_values: Vec::new(),
        array_buffers: Vec::new(),
    };
    for &id in ids {
        if is_message_port(vm, host, id)? {
            let new_id = new_message_port(vm, host)?;
            let new_value = Value::from_object(new_id);
            plan.replacements.insert(id.raw(), new_value);
            plan.port_pairs.push((id, new_id));
            plan.port_values.push(new_value);
        } else {
            let original = Value::from_object(id);
            let bytes = read_bytes_value(vm, host, original)?;
            let view = make_uint8_array(vm, host, &bytes)?;
            let buffer = get_prop_named(vm, host, view, "buffer")?;
            plan.replacements.insert(id.raw(), buffer);
            plan.array_buffers.push(original);
        }
    }
    Ok(plan)
}

fn wire_transfer_peer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    old_id: ObjectId,
    new_id: ObjectId,
    peer: Value,
    plan: &PreparedTransfer,
) -> Result<(), JsError> {
    let Some(peer_id) = peer.as_object() else {
        set_hidden(vm, host, new_id, "__ks_peer", Value::NULL)?;
        return Ok(());
    };
    if let Some(mapped) = plan.replacements.get(&peer_id.raw()).copied() {
        set_hidden(vm, host, new_id, "__ks_peer", mapped)?;
        return Ok(());
    }
    if peer_id == old_id || port_is_inactive(vm, host, peer_id)? {
        set_hidden(vm, host, new_id, "__ks_peer", Value::NULL)?;
        return Ok(());
    }
    set_hidden(vm, host, new_id, "__ks_peer", peer)?;
    set_hidden(vm, host, peer_id, "__ks_peer", Value::from_object(new_id))?;
    Ok(())
}

fn finalize_transfer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    plan: &PreparedTransfer,
) -> Result<(), JsError> {
    for &(old_id, new_id) in &plan.port_pairs {
        let queue = port_queue_value(vm, host, old_id)?;
        let empty = make_js_array(vm, host, &[], None);
        set_hidden(vm, host, new_id, "__ks_queue", queue)?;
        set_hidden(vm, host, old_id, "__ks_queue", empty)?;
        let old_started = get_hidden(vm, host, old_id, "__ks_started").unwrap_or(Value::FALSE);
        set_hidden(vm, host, new_id, "__ks_started", old_started)?;
        let peer = get_hidden(vm, host, old_id, "__ks_peer")?;
        wire_transfer_peer(vm, host, old_id, new_id, peer, plan)?;
        set_hidden(vm, host, old_id, "__ks_detached", Value::TRUE)?;
        set_hidden(vm, host, old_id, "__ks_closed", Value::TRUE)?;
        set_hidden(vm, host, old_id, "__ks_started", Value::FALSE)?;
        if to_bool(vm, old_started) && port_queue_length(vm, host, new_id)? > 0 {
            port_schedule_flush(vm, host, new_id)?;
        }
    }
    for &original in &plan.array_buffers {
        let Ok(transfer) = get_prop_named(vm, host, original, "transfer") else {
            continue;
        };
        if is_callable(vm, transfer) {
            let _ = vm.call_value(transfer, original, &[], host);
        }
    }
    Ok(())
}

pub(super) fn clone_message_with_transfer_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    data: Value,
    transfer_arg: Value,
) -> Result<Value, JsError> {
    let items = message_transfer_items(vm, host, transfer_arg)?;
    let ids = validate_transfer_items(vm, host, &items)?;
    let plan = prepare_transfer(vm, host, &ids)?;
    let mut seen = FxHashMap::default();
    let cloned = clone_message_value(vm, host, data, &mut seen, &plan.replacements)?;
    finalize_transfer(vm, host, &plan)?;
    Ok(cloned)
}

fn clone_message_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
    transfers: &FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    if value.is_symbol() {
        return Err(data_clone_error(vm, host, "Symbol cannot be cloned."));
    }
    let Some(id) = value.as_object() else {
        return Ok(value);
    };
    if let Some(replacement) = transfers.get(&id.raw()).copied() {
        return Ok(replacement);
    }
    if let Some(existing) = seen.get(&id.raw()).copied() {
        return Ok(existing);
    }
    if is_callable(vm, value) {
        return Err(data_clone_error(vm, host, "Function cannot be cloned."));
    }
    if id == global_object_id(vm)
        || is_message_port(vm, host, id)?
        || is_uncloneable_object(vm, host, id)?
    {
        return Err(data_clone_error(vm, host, "Object cannot be cloned."));
    }
    let kind = vm.heap.kind_of(id);
    match kind {
        ObjectKind::Array => clone_array_value(vm, host, id, value, seen, transfers),
        ObjectKind::ArrayBuffer | ObjectKind::TypedArray => {
            clone_bytes_value(vm, host, id, value, kind, seen)
        }
        ObjectKind::Date => clone_date_value(vm, host, id, value, seen),
        ObjectKind::RegExp => clone_regexp_value(vm, host, id, value, seen),
        ObjectKind::Host | ObjectKind::DomNode => {
            Err(data_clone_error(vm, host, "Object cannot be cloned."))
        }
        _ => clone_default_object(vm, host, id, value, seen, transfers),
    }
}

fn clone_default_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
    transfers: &FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    if is_instance_of_global(vm, host, id, "File")? {
        return clone_blob_value(vm, host, id, value, seen, true);
    }
    if is_instance_of_global(vm, host, id, "Blob")? {
        return clone_blob_value(vm, host, id, value, seen, false);
    }
    clone_plain_object(vm, host, id, value, seen, transfers)
}

fn clone_blob_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
    is_file: bool,
) -> Result<Value, JsError> {
    let bytes_value = get_hidden(vm, host, id, "__ks_blob_bytes")?;
    if !bytes_value.is_object() {
        return Err(data_clone_error(vm, host, "Object cannot be cloned."));
    }
    let bytes = read_bytes_value(vm, host, bytes_value)?;
    let type_text = get_hidden_string(vm, host, id, "__ks_blob_type")?.unwrap_or_default();
    let uint8 = make_uint8_array(vm, host, &bytes)?;
    let parts = make_js_array(vm, host, &[uint8], None);
    let options = new_object_with_proto(vm, vm.intrinsics.object_proto);
    let options_value = Value::from_object(options);
    let type_val = str_value(vm, &type_text);
    set_prop_named(vm, host, options_value, "type", type_val)?;
    let clone = if is_file {
        let name = get_prop_named(vm, host, value, "name")?;
        let last_modified = get_prop_named(vm, host, value, "lastModified")?;
        set_prop_named(vm, host, options_value, "lastModified", last_modified)?;
        let ctor = global_value(vm, "File");
        vm.construct_value_with_target(host, ctor, &[parts, name, options_value], ctor)?
    } else {
        let ctor = global_value(vm, "Blob");
        vm.construct_value_with_target(host, ctor, &[parts, options_value], ctor)?
    };
    seen.insert(id.raw(), clone);
    Ok(clone)
}

fn is_uncloneable_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
) -> Result<bool, JsError> {
    for name in ["Event", "URL", "URLSearchParams"] {
        if is_instance_of_global(vm, host, id, name)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_instance_of_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    ctor_name: &str,
) -> Result<bool, JsError> {
    let Some(proto) = proto_of_global(vm, host, ctor_name)? else {
        return Ok(false);
    };
    let mut current = Some(id);
    let mut depth = 0;
    while let Some(cur) = current {
        if cur == proto {
            return Ok(true);
        }
        depth += 1;
        if depth > 64 {
            break;
        }
        current = vm.heap.header(cur).proto;
    }
    Ok(false)
}

fn clone_array_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
    transfers: &FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    let len = array_len(vm, host, value);
    let array = make_js_array(vm, host, &[], None);
    seen.insert(id.raw(), array);
    for index in 0..len {
        let item = get_element(vm, host, value, Value::from_i32(index as i32))?;
        let cloned = clone_message_value(vm, host, item, seen, transfers)?;
        set_element(
            vm,
            host,
            array,
            Value::from_i32(index as i32),
            cloned,
            false,
        )?;
    }
    Ok(array)
}

fn clone_bytes_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    value: Value,
    kind: ObjectKind,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    let bytes = read_bytes_value(vm, host, value)?;
    let view = make_uint8_array(vm, host, &bytes)?;
    if kind == ObjectKind::ArrayBuffer {
        let buffer = get_prop_named(vm, host, view, "buffer")?;
        seen.insert(id.raw(), buffer);
        return Ok(buffer);
    }
    let ctor = get_prop_named(vm, host, value, "constructor")?;
    let len = array_len(vm, host, value);
    if ctor.is_object() && is_callable(vm, ctor) {
        let clone =
            vm.construct_value_with_target(host, ctor, &[Value::from_u32(len as u32)], ctor)?;
        seen.insert(id.raw(), clone);
        for index in 0..len {
            let item = get_element(vm, host, value, Value::from_i32(index as i32))?;
            let _ = set_element(vm, host, clone, Value::from_i32(index as i32), item, false);
        }
        return Ok(clone);
    }
    seen.insert(id.raw(), view);
    Ok(view)
}

fn clone_date_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    let get_time = get_prop_named(vm, host, value, "getTime")?;
    let time = vm.call_value(get_time, value, &[], host)?;
    let date_ctor = global_value(vm, "Date");
    let clone = vm.construct_value_with_target(host, date_ctor, &[time], date_ctor)?;
    seen.insert(id.raw(), clone);
    Ok(clone)
}

fn clone_regexp_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    let source_val = get_prop_named(vm, host, value, "source")?;
    let flags_val = get_prop_named(vm, host, value, "flags")?;
    let source = value_to_string(vm, host, source_val)?;
    let flags = value_to_string(vm, host, flags_val)?;
    let ctor = global_value(vm, "RegExp");
    let source_text = str_value(vm, &source);
    let flags_text = str_value(vm, &flags);
    let clone = vm.call_value(ctor, Value::UNDEFINED, &[source_text, flags_text], host)?;
    seen.insert(id.raw(), clone);
    Ok(clone)
}

fn clone_plain_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
    transfers: &FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    let clone_id = new_object_with_proto(vm, vm.intrinsics.object_proto);
    let clone = Value::from_object(clone_id);
    seen.insert(id.raw(), clone);
    let keys = own_property_keys(vm, host, value)?;
    for key in keys {
        let Some(sid) = key.as_string() else {
            continue;
        };
        let key_text = vm.heap.string_lossy(sid).unwrap_or_default();
        let atom = vm.intern(&key_text);
        let item = get_property(vm, host, value, atom)?;
        let cloned = clone_message_value(vm, host, item, seen, transfers)?;
        let _ = set_property(vm, host, clone, atom, cloned, false);
    }
    Ok(clone)
}

pub(super) fn message_channel_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let constructed = this
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::NativeFn);
    if !constructed {
        return Err(type_error(
            "Failed to construct 'MessageChannel': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        ));
    }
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
    install_accessor(
        vm,
        host,
        port_proto,
        "onmessage",
        Some(port_onmessage_get),
        Some(port_onmessage_set),
    );

    let channel_proto = make_proto(vm, None);
    install_message_channel_proto(vm, host, channel_proto);

    let deliver = {
        let __a = vm.intern("__ks_portDeliver");
        vm.register_native(__a, message_port_deliver)
    };
    let _ = registry_set(vm, host, "portDeliver", deliver);
    let flush = {
        let __a = vm.intern("__ks_portFlush");
        vm.register_native(__a, message_port_flush)
    };
    let _ = registry_set(vm, host, "portFlush", flush);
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
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let constructed = this
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::NativeFn);
    if !constructed {
        return Err(type_error(
            "Failed to construct 'BroadcastChannel': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        ));
    }
    if args.is_empty() {
        return Err(type_error(
            "Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.",
        ));
    }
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
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'postMessage' on 'BroadcastChannel': 1 argument required, but only 0 present.",
        ));
    }
    let closed = get_hidden(vm, host, obj, "__ks_closed")?;
    if to_bool(vm, closed) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "Failed to execute 'postMessage' on 'BroadcastChannel': The channel is closed.",
        ));
    }
    let name = get_prop_named(vm, host, this, "name")
        .map(|v| value_to_string(vm, host, v).unwrap_or_default())
        .unwrap_or_default();
    let data = arg(args, 0);
    let empty = FxHashMap::default();
    let mut probe_seen = FxHashMap::default();
    let _ = clone_message_value(vm, host, data, &mut probe_seen, &empty)?;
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
        let mut seen = FxHashMap::default();
        let cloned = clone_message_value(vm, host, data, &mut seen, &empty)?;
        let _ = timer_schedule(vm, 0.0, None, deliver, vec![target, cloned], false);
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
