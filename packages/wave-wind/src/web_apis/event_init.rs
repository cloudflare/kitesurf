// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Event constructor helpers: init-dictionary readers and base event object construction.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{install_data, install_method, make_js_array, type_error, with_state};

use super::dom_exception::throw_dom_exception;
use super::helpers::{
    arg, arg_string, bool_val, define_hidden, define_prop, define_str_prop, get_global_prop,
    get_prop_named, new_object_with_proto, proto_of_global, set_prop_named, str_value, to_bool,
    value_to_number, value_to_string,
};

pub(super) fn init_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    name: &str,
    default: bool,
) -> Result<bool, JsError> {
    if !init.is_object() {
        return Ok(default);
    }
    let value = get_prop_named(vm, host, init, name)?;
    if value.is_undefined() {
        return Ok(default);
    }
    Ok(to_bool(vm, value))
}

pub(super) fn init_number(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    name: &str,
    default: f64,
) -> Result<f64, JsError> {
    if !init.is_object() {
        return Ok(default);
    }
    let value = get_prop_named(vm, host, init, name)?;
    if value.is_undefined() {
        return Ok(default);
    }
    value_to_number(vm, host, value)
}

pub(super) fn init_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    name: &str,
    default: &str,
) -> Result<Value, JsError> {
    if !init.is_object() {
        return Ok(str_value(vm, default));
    }
    let value = get_prop_named(vm, host, init, name)?;
    if value.is_undefined() {
        return Ok(str_value(vm, default));
    }
    if value.is_string() {
        return Ok(value);
    }
    let text = value_to_string(vm, host, value)?;
    Ok(str_value(vm, &text))
}

pub(super) fn init_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    name: &str,
    default: Value,
) -> Result<Value, JsError> {
    if !init.is_object() {
        return Ok(default);
    }
    let value = get_prop_named(vm, host, init, name)?;
    if value.is_undefined() {
        Ok(default)
    } else {
        Ok(value)
    }
}

pub(super) fn validate_view_value(vm: &Vm, view: Value) -> Result<Value, JsError> {
    if view.is_undefined() || view.is_null() {
        return Ok(Value::NULL);
    }
    let Some(obj) = view.as_object() else {
        return Err(type_error(
            "Failed to construct 'UIEvent': member view is not of type Window.",
        ));
    };
    if vm.global_object != Some(obj) {
        return Err(type_error(
            "Failed to construct 'UIEvent': member view is not of type Window.",
        ));
    }
    Ok(view)
}

pub(super) fn init_view(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
) -> Result<Value, JsError> {
    if !init.is_object() {
        return Ok(Value::NULL);
    }
    let view = get_prop_named(vm, host, init, "view")?;
    validate_view_value(vm, view)
}

pub(super) fn init_ui_event_fields(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    obj: ObjectId,
) -> Result<(), JsError> {
    let view = init_view(vm, host, init)?;
    define_prop(vm, host, obj, "view", view);
    let detail = Value::from_number(init_number(vm, host, init, "detail", 0.0)?);
    define_prop(vm, host, obj, "detail", detail);
    Ok(())
}

pub(super) fn init_arg_num(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<f64, JsError> {
    let value = arg(args, index);
    if value.is_undefined() {
        return Ok(0.0);
    }
    value_to_number(vm, host, value)
}

pub(super) fn init_event_defaults(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    kind: &str,
) {
    let set_bool = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str, value: bool| {
        define_prop(vm, host, obj, name, bool_val(value));
    };
    let set_num = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str, value: f64| {
        define_prop(vm, host, obj, name, Value::from_number(value));
    };
    let set_str = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str, value: &str| {
        let v = str_value(vm, value);
        define_prop(vm, host, obj, name, v);
    };
    let set_null = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str| {
        define_prop(vm, host, obj, name, Value::NULL);
    };
    if matches!(
        kind,
        "UIEvent"
            | "FocusEvent"
            | "MouseEvent"
            | "WheelEvent"
            | "DragEvent"
            | "PointerEvent"
            | "KeyboardEvent"
            | "CompositionEvent"
            | "TextEvent"
            | "InputEvent"
            | "TouchEvent"
    ) {
        set_null(vm, host, "view");
        set_num(vm, host, "detail", 0.0);
    }
    match kind {
        "CustomEvent" => set_null(vm, host, "detail"),
        "UIEvent" => {}
        "MouseEvent" | "WheelEvent" | "DragEvent" | "PointerEvent" => {
            set_num(vm, host, "screenX", 0.0);
            set_num(vm, host, "screenY", 0.0);
            set_num(vm, host, "clientX", 0.0);
            set_num(vm, host, "clientY", 0.0);
            set_num(vm, host, "pageX", 0.0);
            set_num(vm, host, "pageY", 0.0);
            set_num(vm, host, "offsetX", 0.0);
            set_num(vm, host, "offsetY", 0.0);
            set_num(vm, host, "x", 0.0);
            set_num(vm, host, "y", 0.0);
            set_num(vm, host, "button", 0.0);
            set_num(vm, host, "buttons", 0.0);
            set_num(vm, host, "which", 0.0);
            set_num(vm, host, "movementX", 0.0);
            set_num(vm, host, "movementY", 0.0);
            set_null(vm, host, "relatedTarget");
            set_bool(vm, host, "ctrlKey", false);
            set_bool(vm, host, "shiftKey", false);
            set_bool(vm, host, "altKey", false);
            set_bool(vm, host, "metaKey", false);
            if kind == "WheelEvent" {
                set_num(vm, host, "deltaX", 0.0);
                set_num(vm, host, "deltaY", 0.0);
                set_num(vm, host, "deltaZ", 0.0);
                set_num(vm, host, "deltaMode", 0.0);
            }
            if kind == "DragEvent" {
                set_null(vm, host, "dataTransfer");
            }
            if kind == "PointerEvent" {
                set_num(vm, host, "pointerId", 0.0);
                set_str(vm, host, "pointerType", "");
                set_bool(vm, host, "isPrimary", false);
                set_num(vm, host, "width", 1.0);
                set_num(vm, host, "height", 1.0);
                set_num(vm, host, "pressure", 0.0);
                set_num(vm, host, "tangentialPressure", 0.0);
                set_num(vm, host, "tiltX", 0.0);
                set_num(vm, host, "tiltY", 0.0);
                set_num(vm, host, "twist", 0.0);
            }
        }
        "KeyboardEvent" => {
            set_str(vm, host, "key", "");
            set_str(vm, host, "code", "");
            set_num(vm, host, "keyCode", 0.0);
            set_num(vm, host, "which", 0.0);
            set_num(vm, host, "charCode", 0.0);
            set_bool(vm, host, "ctrlKey", false);
            set_bool(vm, host, "shiftKey", false);
            set_bool(vm, host, "altKey", false);
            set_bool(vm, host, "metaKey", false);
            set_bool(vm, host, "repeat", false);
            set_bool(vm, host, "isComposing", false);
            set_num(vm, host, "location", 0.0);
        }
        "FocusEvent" => set_null(vm, host, "relatedTarget"),
        "InputEvent" => {
            set_null(vm, host, "data");
            set_str(vm, host, "inputType", "");
            set_bool(vm, host, "isComposing", false);
        }
        "TouchEvent" => {
            let empty = make_js_array(vm, host, &[], None);
            define_prop(vm, host, obj, "touches", empty);
            define_prop(vm, host, obj, "targetTouches", empty);
            define_prop(vm, host, obj, "changedTouches", empty);
            set_bool(vm, host, "ctrlKey", false);
            set_bool(vm, host, "shiftKey", false);
            set_bool(vm, host, "altKey", false);
            set_bool(vm, host, "metaKey", false);
        }
        "CompositionEvent" | "TextEvent" => set_str(vm, host, "data", ""),
        "GamepadEvent" => set_null(vm, host, "gamepad"),
        "AnimationEvent" => {
            set_str(vm, host, "animationName", "");
            set_num(vm, host, "elapsedTime", 0.0);
            set_str(vm, host, "pseudoElement", "");
        }
        "TransitionEvent" => {
            set_str(vm, host, "propertyName", "");
            set_num(vm, host, "elapsedTime", 0.0);
            set_str(vm, host, "pseudoElement", "");
        }
        "ErrorEvent" => {
            set_str(vm, host, "message", "");
            set_str(vm, host, "filename", "");
            set_num(vm, host, "lineno", 0.0);
            set_num(vm, host, "colno", 0.0);
            set_null(vm, host, "error");
        }
        "ProgressEvent" => {
            set_bool(vm, host, "lengthComputable", false);
            set_num(vm, host, "loaded", 0.0);
            set_num(vm, host, "total", 0.0);
        }
        "PopStateEvent" => set_null(vm, host, "state"),
        "HashChangeEvent" => {
            set_str(vm, host, "oldURL", "");
            set_str(vm, host, "newURL", "");
        }
        "MessageEvent" => {
            set_null(vm, host, "data");
            set_str(vm, host, "origin", "");
            set_str(vm, host, "lastEventId", "");
            set_null(vm, host, "source");
            let ports = make_js_array(vm, host, &[], None);
            define_prop(vm, host, obj, "ports", ports);
        }
        "StorageEvent" => {
            set_null(vm, host, "key");
            set_null(vm, host, "oldValue");
            set_null(vm, host, "newValue");
            set_str(vm, host, "url", "");
            set_null(vm, host, "storageArea");
        }
        "PageTransitionEvent" => set_bool(vm, host, "persisted", false),
        "PromiseRejectionEvent" => {
            set_null(vm, host, "promise");
            define_prop(vm, host, obj, "reason", Value::UNDEFINED);
        }
        "ClipboardEvent" => set_null(vm, host, "clipboardData"),
        "SubmitEvent" => set_null(vm, host, "submitter"),
        "MediaQueryListEvent" => {
            set_str(vm, host, "media", "");
            set_bool(vm, host, "matches", false);
        }
        _ => {}
    }
}

pub(super) fn new_event_base(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    kind: &str,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> Result<ObjectId, JsError> {
    let proto = match proto_of_global(vm, host, kind)? {
        Some(p) => Some(p),
        None => with_state(|s| s.protos.event),
    };
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "type", event_type);
    define_prop(vm, host, obj, "bubbles", bool_val(bubbles));
    define_prop(vm, host, obj, "cancelable", bool_val(cancelable));
    define_prop(vm, host, obj, "composed", Value::FALSE);
    define_prop(vm, host, obj, "defaultPrevented", Value::FALSE);
    define_prop(vm, host, obj, "target", Value::NULL);
    define_prop(vm, host, obj, "srcElement", Value::NULL);
    define_prop(vm, host, obj, "currentTarget", Value::NULL);
    define_prop(vm, host, obj, "eventPhase", Value::from_i32(0));
    define_prop(vm, host, obj, "isTrusted", Value::FALSE);
    let now = with_state(|s| s.timers.now_ms);
    define_prop(vm, host, obj, "timeStamp", Value::from_number(now));
    define_hidden(vm, host, obj, "__ks_stopPropagation", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_stopImmediatePropagation", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_dispatching", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_initialized", Value::TRUE);
    let kind_val = str_value(vm, kind);
    define_hidden(vm, host, obj, "__ks_kind", kind_val);
    let path = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_path", path);
    init_event_defaults(vm, host, obj, kind);
    Ok(obj)
}

pub fn create_event_obj(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    kind: &str,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> Value {
    let kind = match kind {
        "HTMLEvents" => "Event",
        "UIEvents" => "UIEvent",
        "MouseEvents" => "MouseEvent",
        "KeyboardEvents" => "KeyboardEvent",
        "FocusEvents" => "FocusEvent",
        "InputEvents" => "InputEvent",
        "MessageEvents" => "MessageEvent",
        "StorageEvents" => "StorageEvent",
        "PopStateEvent" => "PopStateEvent",
        other => other,
    };
    match new_event_base(vm, host, kind, event_type, bubbles, cancelable) {
        Ok(id) => {
            let _ = set_prop_named(vm, host, Value::from_object(id), "isTrusted", Value::TRUE);
            Value::from_object(id)
        }
        Err(_) => Value::NULL,
    }
}

fn legacy_create_event_kind(interface: &str) -> Option<&'static str> {
    let matches = |name: &str| interface.eq_ignore_ascii_case(name);
    if matches("beforeunloadevent") {
        Some("BeforeUnloadEvent")
    } else if matches("compositionevent") {
        Some("CompositionEvent")
    } else if matches("customevent") {
        Some("CustomEvent")
    } else if matches("devicemotionevent") {
        Some("DeviceMotionEvent")
    } else if matches("deviceorientationevent") {
        Some("DeviceOrientationEvent")
    } else if matches("dragevent") {
        Some("DragEvent")
    } else if matches("event") || matches("events") || matches("htmlevents") {
        Some("Event")
    } else if matches("focusevent") {
        Some("FocusEvent")
    } else if matches("hashchangeevent") {
        Some("HashChangeEvent")
    } else if matches("keyboardevent") {
        Some("KeyboardEvent")
    } else if matches("messageevent") {
        Some("MessageEvent")
    } else if matches("mouseevent") || matches("mouseevents") {
        Some("MouseEvent")
    } else if matches("storageevent") {
        Some("StorageEvent")
    } else if matches("svgevents") {
        Some("Event")
    } else if matches("textevent") {
        Some("CompositionEvent")
    } else if matches("touchevent") {
        Some("TouchEvent")
    } else if matches("uievent") || matches("uievents") {
        Some("UIEvent")
    } else {
        None
    }
}

fn document_create_event_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let interface = arg_string(vm, host, args, 0)?;
    let Some(kind) = legacy_create_event_kind(&interface) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "The provided event type is not supported by Document.createEvent.",
        ));
    };
    let obj = new_event_base(vm, host, kind, "", false, false)?;
    define_hidden(vm, host, obj, "__ks_initialized", Value::FALSE);
    Ok(Value::from_object(obj))
}

pub(super) fn install_document_create_event(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    // WPT checks window.TextEvent.prototype for the legacy alias; alias it to CompositionEvent.
    if let Ok(comp) = get_global_prop(vm, host, "CompositionEvent")
        && comp.is_object()
        && let Some(global) = vm.global_object
    {
        install_data(vm, host, global, "TextEvent", comp, true, false, true);
        let atom = vm.intern("TextEvent");
        vm.declare_global(atom, comp, true);
    }
    if let Some(document) = proto_of_global(vm, host, "Document").ok().flatten() {
        install_method(
            vm,
            host,
            document,
            "createEvent",
            document_create_event_native,
        );
    }
}
