// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `DOMException`, `AbortController` and `AbortSignal` bindings.

use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, set_element};

use crate::state::{
    install_ctor, install_data, install_method, make_js_array, make_proto, with_state,
    with_state_mut,
};

use super::event_dispatch::dispatch_object_event;
use super::event_init::create_event_obj;
use super::helpers::{
    arg, arg_string, array_len, define_prop, define_str_prop, get_prop_bool, get_prop_named,
    illegal_constructor, install_symbol_data, new_object_with_proto, proto_of_global,
    set_prop_named, str_value, this_obj, to_bool, value_to_number, value_to_string,
};
use super::timers::timer_schedule;

// ---------------------------------------------------------------------------
// DOMException, AbortController, AbortSignal
// ---------------------------------------------------------------------------

pub(super) fn dom_exception_code(name: &str) -> i32 {
    match name {
        "IndexSizeError" => 1,
        "HierarchyRequestError" => 3,
        "WrongDocumentError" => 4,
        "InvalidCharacterError" => 5,
        "NoModificationAllowedError" => 7,
        "NotFoundError" => 8,
        "NotSupportedError" => 9,
        "InUseAttributeError" => 10,
        "InvalidStateError" => 11,
        "SyntaxError" => 12,
        "InvalidModificationError" => 13,
        "NamespaceError" => 14,
        "InvalidAccessError" => 15,
        "TypeMismatchError" => 17,
        "SecurityError" => 18,
        "NetworkError" => 19,
        "AbortError" => 20,
        "URLMismatchError" => 21,
        "QuotaExceededError" => 22,
        "TimeoutError" => 23,
        "InvalidNodeTypeError" => 24,
        "DataCloneError" => 25,
        _ => 0,
    }
}

pub(super) fn make_dom_exception(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    message: &str,
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "DOMException")?.or(vm.intrinsics.error_proto);
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "message", message);
    define_str_prop(vm, host, obj, "name", name);
    define_prop(
        vm,
        host,
        obj,
        "code",
        Value::from_i32(dom_exception_code(name)),
    );
    Ok(Value::from_object(obj))
}

pub(super) fn throw_dom_exception(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    message: &str,
) -> JsError {
    let value = make_dom_exception(vm, host, name, message).unwrap_or(Value::NULL);
    let error = JsError::new(ErrorKind::Error, format!("{name}: {message}"));
    vm.record_thrown_value(error.clone(), value);
    error
}

pub(super) fn dom_exception_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let message = if arg(args, 0).is_undefined() {
        String::new()
    } else {
        arg_string(vm, host, args, 0)?
    };
    let name = if arg(args, 1).is_undefined() {
        "Error".to_owned()
    } else {
        arg_string(vm, host, args, 1)?
    };
    make_dom_exception(vm, host, &name, &message)
}

pub(super) fn install_dom_exception(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = {
        let __p = vm.intrinsics.error_proto;
        make_proto(vm, __p)
    };
    with_state_mut(|s| s.protos.dom_exception = Some(proto));
    let ctor = install_ctor(vm, host, "DOMException", proto, dom_exception_ctor);
    for (name, code) in [
        ("INDEX_SIZE_ERR", 1),
        ("DOMSTRING_SIZE_ERR", 2),
        ("HIERARCHY_REQUEST_ERR", 3),
        ("WRONG_DOCUMENT_ERR", 4),
        ("INVALID_CHARACTER_ERR", 5),
        ("NO_DATA_ALLOWED_ERR", 6),
        ("NO_MODIFICATION_ALLOWED_ERR", 7),
        ("NOT_FOUND_ERR", 8),
        ("NOT_SUPPORTED_ERR", 9),
        ("INUSE_ATTRIBUTE_ERR", 10),
        ("INVALID_STATE_ERR", 11),
        ("SYNTAX_ERR", 12),
        ("INVALID_MODIFICATION_ERR", 13),
        ("NAMESPACE_ERR", 14),
        ("INVALID_ACCESS_ERR", 15),
        ("VALIDATION_ERR", 16),
        ("TYPE_MISMATCH_ERR", 17),
        ("SECURITY_ERR", 18),
        ("NETWORK_ERR", 19),
        ("ABORT_ERR", 20),
        ("URL_MISMATCH_ERR", 21),
        ("QUOTA_EXCEEDED_ERR", 22),
        ("TIMEOUT_ERR", 23),
        ("INVALID_NODE_TYPE_ERR", 24),
        ("DATA_CLONE_ERR", 25),
    ] {
        install_data(
            vm,
            host,
            ctor,
            name,
            Value::from_i32(code),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            proto,
            name,
            Value::from_i32(code),
            false,
            true,
            false,
        );
    }
}

pub(super) fn new_abort_signal(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "AbortSignal")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "aborted", Value::FALSE);
    define_prop(vm, host, obj, "reason", Value::UNDEFINED);
    define_prop(vm, host, obj, "onabort", Value::NULL);
    Ok(obj)
}

pub(super) fn abort_signal_static_abort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let signal = new_abort_signal(vm, host)?;
    let reason = if arg(args, 0).is_undefined() {
        make_dom_exception(vm, host, "AbortError", "The operation was aborted.")?
    } else {
        arg(args, 0)
    };
    abort_signal_with_reason(vm, host, Value::from_object(signal), reason)?;
    Ok(Value::from_object(signal))
}

fn add_signal_dependent(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    target: Value,
) -> Result<(), JsError> {
    let Some(source_obj) = source.as_object() else {
        return Ok(());
    };
    let existing = get_prop_named(vm, host, source, "__ks_dependents")?;
    let list = if existing.is_object() {
        existing
    } else {
        let list = make_js_array(vm, host, &[], None);
        define_prop(vm, host, source_obj, "__ks_dependents", list);
        list
    };
    let len = array_len(vm, host, list);
    set_element(vm, host, list, Value::from_i32(len as i32), target, false)?;
    Ok(())
}

fn propagate_dependents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    signal: Value,
    reason: Value,
) -> Result<(), JsError> {
    let dependents = get_prop_named(vm, host, signal, "__ks_dependents")?;
    if !dependents.is_object() {
        return Ok(());
    }
    let len = array_len(vm, host, dependents);
    for i in 0..len {
        let target = get_element(vm, host, dependents, Value::from_i32(i as i32))?;
        abort_signal_with_reason(vm, host, target, reason)?;
    }
    Ok(())
}

fn abort_signal_with_reason(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    signal: Value,
    reason: Value,
) -> Result<(), JsError> {
    if get_prop_bool(vm, host, signal, "aborted") {
        return Ok(());
    }
    let _ = set_prop_named(vm, host, signal, "aborted", Value::TRUE);
    let _ = set_prop_named(vm, host, signal, "reason", reason);
    let Some(signal_id) = signal.as_object() else {
        return Ok(());
    };
    let event = create_event_obj(vm, host, "Event", "abort", false, false);
    let _ = dispatch_object_event(vm, host, signal_id, event);
    propagate_dependents(vm, host, signal, reason)
}

fn abort_signal_timeout_fire(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let signal = arg(args, 0);
    let reason = make_dom_exception(vm, host, "TimeoutError", "The operation timed out.")?;
    abort_signal_with_reason(vm, host, signal, reason)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn abort_signal_static_timeout(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let signal = new_abort_signal(vm, host)?;
    let raw = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    let delay = if raw.is_finite() && raw > 0.0 {
        raw
    } else {
        0.0
    };
    let atom = vm.intern("abortSignalTimeout");
    let callback = vm.register_native(atom, abort_signal_timeout_fire);
    let _ = timer_schedule(
        vm,
        delay,
        None,
        callback,
        vec![Value::from_object(signal)],
        false,
    );
    Ok(Value::from_object(signal))
}

pub(super) fn abort_signal_static_any(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let signal = new_abort_signal(vm, host)?;
    let signal_val = Value::from_object(signal);
    let signals = arg(args, 0);
    if !signals.is_object() {
        return Ok(signal_val);
    }
    let len = array_len(vm, host, signals);
    for i in 0..len {
        let item = get_element(vm, host, signals, Value::from_i32(i as i32))?;
        if get_prop_bool(vm, host, item, "aborted") {
            let reason = get_prop_named(vm, host, item, "reason").unwrap_or(Value::UNDEFINED);
            abort_signal_with_reason(vm, host, signal_val, reason)?;
            break;
        }
        add_signal_dependent(vm, host, item, signal_val)?;
    }
    Ok(signal_val)
}

pub(super) fn abort_signal_throw_if_aborted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if get_prop_bool(vm, host, this, "aborted") {
        let reason = get_prop_named(vm, host, this, "reason")?;
        let text = value_to_string(vm, host, reason).unwrap_or_else(|_| "AbortError".to_owned());
        let error = JsError::new(ErrorKind::Error, text);
        vm.record_thrown_value(error.clone(), reason);
        return Err(error);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn abort_controller_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "AbortController")?;
    let obj = new_object_with_proto(vm, proto);
    let signal = new_abort_signal(vm, host)?;
    define_prop(vm, host, obj, "signal", Value::from_object(signal));
    Ok(Value::from_object(obj))
}

pub(super) fn abort_controller_abort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    this_obj(this)?;
    let signal = get_prop_named(vm, host, this, "signal")?;
    if signal.as_object().is_none() {
        return Ok(Value::UNDEFINED);
    }
    let aborted = get_prop_named(vm, host, signal, "aborted")?;
    if to_bool(vm, aborted) {
        return Ok(Value::UNDEFINED);
    }
    let reason = if arg(args, 0).is_undefined() {
        make_dom_exception(vm, host, "AbortError", "The operation was aborted.")?
    } else {
        arg(args, 0)
    };
    abort_signal_with_reason(vm, host, signal, reason)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn install_abort(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let signal_proto = make_proto(vm, parent);
    with_state_mut(|s| s.protos.abort_signal = Some(signal_proto));
    let signal_ctor = install_ctor(vm, host, "AbortSignal", signal_proto, illegal_constructor);
    install_method(
        vm,
        host,
        signal_proto,
        "throwIfAborted",
        abort_signal_throw_if_aborted,
    );
    install_method(vm, host, signal_ctor, "abort", abort_signal_static_abort);
    install_method(
        vm,
        host,
        signal_ctor,
        "timeout",
        abort_signal_static_timeout,
    );
    install_method(vm, host, signal_ctor, "any", abort_signal_static_any);
    let signal_tag = str_value(vm, "AbortSignal");
    install_symbol_data(vm, host, signal_proto, "toStringTag", signal_tag);

    let controller_proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.abort_controller = Some(controller_proto));
    install_ctor(
        vm,
        host,
        "AbortController",
        controller_proto,
        abort_controller_ctor,
    );
    install_method(vm, host, controller_proto, "abort", abort_controller_abort);
    let controller_tag = str_value(vm, "AbortController");
    install_symbol_data(vm, host, controller_proto, "toStringTag", controller_tag);
}
