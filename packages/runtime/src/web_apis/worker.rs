// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dedicated `Worker` constructor, message posting and incoming event delivery.

use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{
    WorkerOutboundEvent, install_ctor, install_method, make_proto, type_error, with_state,
    with_state_mut,
};

use super::helpers::{
    arg, arg_string, define_prop, get_prop_named, get_prop_str, json_parse, json_stringify,
    new_object_with_proto, proto_of_global, set_prop_named, str_value, this_obj,
};
use super::event_init::create_event_obj;
use super::event_dispatch::dispatch_object_event;
use super::dom_exception::throw_dom_exception;
use super::messaging::clone_message_with_transfer_arg;

/// One incoming worker event delivered by `__ks.deliverWorkerEvent`.
pub(crate) struct WorkerEventDelivery<'a> {
    pub kind: &'a str,
    pub data_json: Option<&'a str>,
    pub message: &'a str,
    pub filename: &'a str,
    pub lineno: f64,
    pub colno: f64,
}

fn worker_id_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Option<u32>, JsError> {
    let value = get_prop_named(vm, host, Value::from_object(obj), "__ks_worker_id")?;
    let id = value.as_f64().map(|n| n as u32).filter(|id| *id > 0);
    Ok(id)
}

fn validate_worker_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    href: &str,
) -> Result<(), JsError> {
    let Ok(parsed) = url::Url::parse(href) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Failed to construct 'Worker': Invalid URL",
        ));
    };
    match parsed.scheme() {
        "http" | "https" => {
            let same_origin = with_state(|s| s.url.origin() == parsed.origin());
            if !same_origin {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "SecurityError",
                    "Failed to construct 'Worker': Script URL is not same-origin with the creator",
                ));
            }
            Ok(())
        }
        "blob" | "data" => Ok(()),
        _ => Err(throw_dom_exception(
            vm,
            host,
            "SecurityError",
            "Failed to construct 'Worker': Unsupported URL scheme",
        )),
    }
}

fn record_worker_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: u32, name: &str) {
    if name.is_empty() {
        return;
    }
    let value = str_value(vm, name);
    let Some(json) = json_stringify(vm, host, value) else {
        return;
    };
    let script =
        format!("(globalThis.__ksWorkerNames||(globalThis.__ksWorkerNames={{}}))[{id}]={json};");
    let _ = vm.eval_source_named(host, &script, Some("<ks-worker-name>"));
}

pub(super) fn worker_ctor(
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
            "Failed to construct 'Worker': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        ));
    }
    if args.is_empty() {
        return Err(throw_dom_exception(
            vm,
            host,
            "TypeError",
            "Failed to construct 'Worker': 1 argument required, but only 0 present.",
        ));
    }
    let raw_url = arg_string(vm, host, args, 0)?;
    let resolved = with_state(|s| s.resolve_url(&raw_url).map(|u| u.to_string()));
    let Some(url) = resolved else {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Invalid worker URL",
        ));
    };
    validate_worker_url(vm, host, &url)?;
    let options = arg(args, 1);
    let name = get_prop_str(vm, host, options, "name");
    let module = get_prop_str(vm, host, options, "type").eq_ignore_ascii_case("module");
    let proto = proto_of_global(vm, host, "Worker")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "onmessage", Value::NULL);
    define_prop(vm, host, obj, "onmessageerror", Value::NULL);
    define_prop(vm, host, obj, "onerror", Value::NULL);
    let worker_id = with_state_mut(|s| {
        s.next_worker_id = s.next_worker_id.wrapping_add(1).max(1);
        let id = s.next_worker_id;
        s.workers.insert(format!("w{id}"), Value::from_object(obj));
        s.worker_events.push(WorkerOutboundEvent::Create {
            worker_id: id,
            url,
            module,
        });
        id
    });
    define_prop(vm, host, obj, "__ks_worker_id", Value::from_u32(worker_id));
    record_worker_name(vm, host, worker_id, &name);
    Ok(Value::from_object(obj))
}

pub(super) fn worker_post_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'postMessage' on 'Worker': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    let Some(worker_id) = worker_id_of(vm, host, obj)? else {
        return Ok(Value::UNDEFINED);
    };
    let data = arg(args, 0);
    let cloned = clone_message_with_transfer_arg(vm, host, data, arg(args, 1))?;
    let data_json = json_stringify(vm, host, cloned).unwrap_or_else(|| "null".to_owned());
    with_state_mut(|s| {
        s.worker_events.push(WorkerOutboundEvent::PostMessage {
            worker_id,
            data_json,
        });
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn worker_terminate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some(worker_id) = worker_id_of(vm, host, obj)? else {
        return Ok(Value::UNDEFINED);
    };
    with_state_mut(|s| {
        s.workers.remove(&format!("w{worker_id}"));
        s.worker_events
            .push(WorkerOutboundEvent::Terminate { worker_id });
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn install_worker(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    with_state_mut(|s| s.protos.worker = Some(proto));
    install_ctor(vm, host, "Worker", proto, worker_ctor);
    install_method(vm, host, proto, "postMessage", worker_post_message);
    install_method(vm, host, proto, "terminate", worker_terminate);
}

/// Dispatches one incoming worker message or error event onto the page's `Worker` object.
pub(crate) fn worker_deliver_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    worker_obj: ObjectId,
    event: &WorkerEventDelivery<'_>,
) -> Result<(), JsError> {
    match event.kind {
        "message" => {
            let data = match event.data_json {
                Some(text) => json_parse(vm, host, text).unwrap_or(Value::NULL),
                None => Value::NULL,
            };
            let msg = create_event_obj(vm, host, "MessageEvent", "message", false, false);
            if msg.as_object().is_some() {
                let _ = set_prop_named(vm, host, msg, "data", data);
                let origin = str_value(vm, "");
                let _ = set_prop_named(vm, host, msg, "origin", origin);
            }
            let _ = dispatch_object_event(vm, host, worker_obj, msg);
        }
        "error" => {
            let err_event = create_event_obj(vm, host, "ErrorEvent", "error", false, true);
            if err_event.as_object().is_some() {
                let message = str_value(vm, event.message);
                let filename = str_value(vm, event.filename);
                let _ = set_prop_named(vm, host, err_event, "message", message);
                let _ = set_prop_named(vm, host, err_event, "filename", filename);
                let lineno = Value::from_number(event.lineno);
                let colno = Value::from_number(event.colno);
                let _ = set_prop_named(vm, host, err_event, "lineno", lineno);
                let _ = set_prop_named(vm, host, err_event, "colno", colno);
            }
            let _ = dispatch_object_event(vm, host, worker_obj, err_event);
        }
        "loadError" => {
            let err_event = create_event_obj(vm, host, "Event", "error", false, false);
            let _ = dispatch_object_event(vm, host, worker_obj, err_event);
        }
        _ => {}
    }
    Ok(())
}
