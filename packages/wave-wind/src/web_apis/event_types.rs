// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Event class constructors, constructor macros and the event prototype installer.

use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{NativeFnPtr, Vm, get_element};

use crate::state::{
    PendingFetch, install_accessor, install_ctor, install_data, install_method, make_js_array,
    make_proto, type_error, with_state, with_state_mut,
};

use super::helpers::{
    arg, arg_string, array_len, bool_val, define_hidden, define_hidden_str, define_prop,
    define_str_prop, get_hidden, get_hidden_string, get_prop_bool, get_prop_named,
    illegal_constructor, install_symbol_data, install_symbol_method, make_iterator,
    new_object_with_proto, proto_of_global, registry_get, registry_set, set_hidden, set_prop_named,
    str_value, this_obj, to_bool, unwrap_node_arg, value_to_number, value_to_string,
    wrap_node_value,
};
use super::event_init::{
    create_event_obj, init_arg_num, init_bool, init_number, init_string, init_ui_event_fields,
    init_value, new_event_base,
};
use super::event_core::{
    apply_init_event, custom_event_init_custom_event, event_cancel_bubble_getter,
    event_cancel_bubble_setter, event_composed_path, event_init_event, event_prevent_default,
    event_return_value_getter, event_return_value_setter, event_stop_immediate_propagation,
    event_stop_propagation, keyboard_event_init_keyboard_event, keyboard_get_modifier_state,
    mouse_event_init_mouse_event, mouse_get_modifier_state, ui_event_init_ui_event,
};
use super::event_dispatch::{
    dispatch_event_core, dispatch_object_event, event_hidden_flag, node_has_attr,
};
use super::dom_exception::throw_dom_exception;
use super::headers::{headers_entries, js_array_to_bytes};
use super::node_overrides::install_platform_event_overrides;

macro_rules! field_bool {
    ($vm:expr, $host:expr, $init:expr, $obj:expr, $name:literal, $default:expr) => {{
        let __v = bool_val(init_bool($vm, $host, $init, $name, $default)?);
        define_prop($vm, $host, $obj, $name, __v);
    }};
}

macro_rules! field_num {
    ($vm:expr, $host:expr, $init:expr, $obj:expr, $name:literal, $default:expr) => {{
        let __v = Value::from_number(init_number($vm, $host, $init, $name, $default)?);
        define_prop($vm, $host, $obj, $name, __v);
    }};
}

macro_rules! field_str {
    ($vm:expr, $host:expr, $init:expr, $obj:expr, $name:literal, $default:expr) => {{
        let __v = init_string($vm, $host, $init, $name, $default)?;
        define_prop($vm, $host, $obj, $name, __v);
    }};
}

macro_rules! field_val {
    ($vm:expr, $host:expr, $init:expr, $obj:expr, $name:literal, $default:expr) => {{
        let __v = init_value($vm, $host, $init, $name, $default)?;
        define_prop($vm, $host, $obj, $name, __v);
    }};
}

fn init_modifier_state_fields(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    obj: ObjectId,
) -> Result<(), JsError> {
    for name in [
        "modifierAltGraph",
        "modifierCapsLock",
        "modifierFn",
        "modifierFnLock",
        "modifierNumLock",
        "modifierScrollLock",
        "modifierSymbol",
        "modifierSymbolLock",
        "modifierOS",
        "modifierSuper",
        "modifierHyper",
        "modifierAccel",
    ] {
        let value = bool_val(init_bool(vm, host, init, name, false)?);
        define_prop(vm, host, obj, name, value);
    }
    Ok(())
}

macro_rules! event_ctor_fn {
    ($name:ident, $kind:literal, |$vm:ident, $host:ident, $init:ident, $obj:ident| $($body:tt)*) => {
        fn $name(
            $vm: &mut Vm,
            $host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let constructed = this
                .as_object()
                .is_some_and(|id| $vm.heap.kind_of(id) == ObjectKind::NativeFn);
            if !constructed {
                return Err(type_error(&format!(
                    "Failed to construct '{}': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
                    $kind
                )));
            }
            let event_type = if args.is_empty() {
                String::new()
            } else {
                value_to_string($vm, $host, arg(args, 0))?
            };
            let $init = arg(args, 1);
            let bubbles = init_bool($vm, $host, $init, "bubbles", false)?;
            let cancelable = init_bool($vm, $host, $init, "cancelable", false)?;
            let composed = init_bool($vm, $host, $init, "composed", false)?;
            let $obj = new_event_base($vm, $host, $kind, &event_type, bubbles, cancelable)?;
            if composed {
                define_prop($vm, $host, $obj, "composed", Value::TRUE);
            }
            $($body)*
            Ok(Value::from_object($obj))
        }
    };
}

event_ctor_fn!(custom_event_ctor, "CustomEvent", |vm, host, init, obj| {
    field_val!(vm, host, init, obj, "detail", Value::NULL);
});
event_ctor_fn!(ui_event_ctor, "UIEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
});
event_ctor_fn!(mouse_event_ctor, "MouseEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_num!(vm, host, init, obj, "screenX", 0.0);
    field_num!(vm, host, init, obj, "screenY", 0.0);
    field_num!(vm, host, init, obj, "clientX", 0.0);
    field_num!(vm, host, init, obj, "clientY", 0.0);
    field_num!(vm, host, init, obj, "pageX", 0.0);
    field_num!(vm, host, init, obj, "pageY", 0.0);
    field_num!(vm, host, init, obj, "offsetX", 0.0);
    field_num!(vm, host, init, obj, "offsetY", 0.0);
    field_num!(vm, host, init, obj, "x", 0.0);
    field_num!(vm, host, init, obj, "y", 0.0);
    field_num!(vm, host, init, obj, "button", 0.0);
    field_num!(vm, host, init, obj, "buttons", 0.0);
    field_num!(vm, host, init, obj, "movementX", 0.0);
    field_num!(vm, host, init, obj, "movementY", 0.0);
    field_val!(vm, host, init, obj, "relatedTarget", Value::NULL);
    field_bool!(vm, host, init, obj, "ctrlKey", false);
    field_bool!(vm, host, init, obj, "shiftKey", false);
    field_bool!(vm, host, init, obj, "altKey", false);
    field_bool!(vm, host, init, obj, "metaKey", false);
    init_modifier_state_fields(vm, host, init, obj)?;
});
event_ctor_fn!(wheel_event_ctor, "WheelEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_num!(vm, host, init, obj, "screenX", 0.0);
    field_num!(vm, host, init, obj, "screenY", 0.0);
    field_num!(vm, host, init, obj, "clientX", 0.0);
    field_num!(vm, host, init, obj, "clientY", 0.0);
    field_num!(vm, host, init, obj, "pageX", 0.0);
    field_num!(vm, host, init, obj, "pageY", 0.0);
    field_num!(vm, host, init, obj, "button", 0.0);
    field_num!(vm, host, init, obj, "buttons", 0.0);
    field_val!(vm, host, init, obj, "relatedTarget", Value::NULL);
    field_bool!(vm, host, init, obj, "ctrlKey", false);
    field_bool!(vm, host, init, obj, "shiftKey", false);
    field_bool!(vm, host, init, obj, "altKey", false);
    field_bool!(vm, host, init, obj, "metaKey", false);
    init_modifier_state_fields(vm, host, init, obj)?;
    field_num!(vm, host, init, obj, "deltaX", 0.0);
    field_num!(vm, host, init, obj, "deltaY", 0.0);
    field_num!(vm, host, init, obj, "deltaZ", 0.0);
    field_num!(vm, host, init, obj, "deltaMode", 0.0);
});
event_ctor_fn!(drag_event_ctor, "DragEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_num!(vm, host, init, obj, "screenX", 0.0);
    field_num!(vm, host, init, obj, "screenY", 0.0);
    field_num!(vm, host, init, obj, "clientX", 0.0);
    field_num!(vm, host, init, obj, "clientY", 0.0);
    field_num!(vm, host, init, obj, "pageX", 0.0);
    field_num!(vm, host, init, obj, "pageY", 0.0);
    field_num!(vm, host, init, obj, "button", 0.0);
    field_num!(vm, host, init, obj, "buttons", 0.0);
    field_val!(vm, host, init, obj, "relatedTarget", Value::NULL);
    field_bool!(vm, host, init, obj, "ctrlKey", false);
    field_bool!(vm, host, init, obj, "shiftKey", false);
    field_bool!(vm, host, init, obj, "altKey", false);
    field_bool!(vm, host, init, obj, "metaKey", false);
    init_modifier_state_fields(vm, host, init, obj)?;
    field_val!(vm, host, init, obj, "dataTransfer", Value::NULL);
});
event_ctor_fn!(
    device_orientation_event_ctor,
    "DeviceOrientationEvent",
    |vm, host, init, obj| {
        field_val!(vm, host, init, obj, "alpha", Value::NULL);
        field_val!(vm, host, init, obj, "beta", Value::NULL);
        field_val!(vm, host, init, obj, "gamma", Value::NULL);
        field_bool!(vm, host, init, obj, "absolute", false);
    }
);
event_ctor_fn!(
    device_motion_event_ctor,
    "DeviceMotionEvent",
    |vm, host, init, obj| {
        field_val!(vm, host, init, obj, "acceleration", Value::NULL);
        field_val!(
            vm,
            host,
            init,
            obj,
            "accelerationIncludingGravity",
            Value::NULL
        );
        field_val!(vm, host, init, obj, "rotationRate", Value::NULL);
        field_num!(vm, host, init, obj, "interval", 0.0);
    }
);
event_ctor_fn!(pointer_event_ctor, "PointerEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_num!(vm, host, init, obj, "screenX", 0.0);
    field_num!(vm, host, init, obj, "screenY", 0.0);
    field_num!(vm, host, init, obj, "clientX", 0.0);
    field_num!(vm, host, init, obj, "clientY", 0.0);
    field_num!(vm, host, init, obj, "pageX", 0.0);
    field_num!(vm, host, init, obj, "pageY", 0.0);
    field_num!(vm, host, init, obj, "button", 0.0);
    field_num!(vm, host, init, obj, "buttons", 0.0);
    field_val!(vm, host, init, obj, "relatedTarget", Value::NULL);
    field_bool!(vm, host, init, obj, "ctrlKey", false);
    field_bool!(vm, host, init, obj, "shiftKey", false);
    field_bool!(vm, host, init, obj, "altKey", false);
    field_bool!(vm, host, init, obj, "metaKey", false);
    init_modifier_state_fields(vm, host, init, obj)?;
    field_num!(vm, host, init, obj, "pointerId", 0.0);
    field_str!(vm, host, init, obj, "pointerType", "");
    field_bool!(vm, host, init, obj, "isPrimary", false);
    field_num!(vm, host, init, obj, "width", 1.0);
    field_num!(vm, host, init, obj, "height", 1.0);
    field_num!(vm, host, init, obj, "pressure", 0.0);
    field_num!(vm, host, init, obj, "tangentialPressure", 0.0);
    field_num!(vm, host, init, obj, "tiltX", 0.0);
    field_num!(vm, host, init, obj, "tiltY", 0.0);
    field_num!(vm, host, init, obj, "twist", 0.0);
});
event_ctor_fn!(
    keyboard_event_ctor,
    "KeyboardEvent",
    |vm, host, init, obj| {
        init_ui_event_fields(vm, host, init, obj)?;
        field_str!(vm, host, init, obj, "key", "");
        field_str!(vm, host, init, obj, "code", "");
        field_num!(vm, host, init, obj, "keyCode", 0.0);
        field_num!(vm, host, init, obj, "which", 0.0);
        field_num!(vm, host, init, obj, "charCode", 0.0);
        field_bool!(vm, host, init, obj, "ctrlKey", false);
        field_bool!(vm, host, init, obj, "shiftKey", false);
        field_bool!(vm, host, init, obj, "altKey", false);
        field_bool!(vm, host, init, obj, "metaKey", false);
        init_modifier_state_fields(vm, host, init, obj)?;
        field_bool!(vm, host, init, obj, "repeat", false);
        field_bool!(vm, host, init, obj, "isComposing", false);
        field_num!(vm, host, init, obj, "location", 0.0);
    }
);
event_ctor_fn!(focus_event_ctor, "FocusEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_val!(vm, host, init, obj, "relatedTarget", Value::NULL);
});
event_ctor_fn!(input_event_ctor, "InputEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_val!(vm, host, init, obj, "data", Value::NULL);
    field_str!(vm, host, init, obj, "inputType", "");
    field_bool!(vm, host, init, obj, "isComposing", false);
});
event_ctor_fn!(touch_event_ctor, "TouchEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_val!(vm, host, init, obj, "touches", Value::NULL);
    field_val!(vm, host, init, obj, "targetTouches", Value::NULL);
    field_val!(vm, host, init, obj, "changedTouches", Value::NULL);
    field_bool!(vm, host, init, obj, "ctrlKey", false);
    field_bool!(vm, host, init, obj, "shiftKey", false);
    field_bool!(vm, host, init, obj, "altKey", false);
    field_bool!(vm, host, init, obj, "metaKey", false);
    init_modifier_state_fields(vm, host, init, obj)?;
});
event_ctor_fn!(
    composition_event_ctor,
    "CompositionEvent",
    |vm, host, init, obj| {
        init_ui_event_fields(vm, host, init, obj)?;
        field_str!(vm, host, init, obj, "data", "");
    }
);
event_ctor_fn!(text_event_ctor, "TextEvent", |vm, host, init, obj| {
    init_ui_event_fields(vm, host, init, obj)?;
    field_str!(vm, host, init, obj, "data", "");
});
event_ctor_fn!(gamepad_event_ctor, "GamepadEvent", |vm, host, init, obj| {
    field_val!(vm, host, init, obj, "gamepad", Value::NULL);
});
event_ctor_fn!(
    animation_event_ctor,
    "AnimationEvent",
    |vm, host, init, obj| {
        field_str!(vm, host, init, obj, "animationName", "");
        field_num!(vm, host, init, obj, "elapsedTime", 0.0);
        field_str!(vm, host, init, obj, "pseudoElement", "");
    }
);
event_ctor_fn!(
    transition_event_ctor,
    "TransitionEvent",
    |vm, host, init, obj| {
        field_str!(vm, host, init, obj, "propertyName", "");
        field_num!(vm, host, init, obj, "elapsedTime", 0.0);
        field_str!(vm, host, init, obj, "pseudoElement", "");
    }
);
event_ctor_fn!(error_event_ctor, "ErrorEvent", |vm, host, init, obj| {
    field_str!(vm, host, init, obj, "message", "");
    field_str!(vm, host, init, obj, "filename", "");
    field_num!(vm, host, init, obj, "lineno", 0.0);
    field_num!(vm, host, init, obj, "colno", 0.0);
    field_val!(vm, host, init, obj, "error", Value::NULL);
});
event_ctor_fn!(
    progress_event_ctor,
    "ProgressEvent",
    |vm, host, init, obj| {
        field_bool!(vm, host, init, obj, "lengthComputable", false);
        field_num!(vm, host, init, obj, "loaded", 0.0);
        field_num!(vm, host, init, obj, "total", 0.0);
    }
);
event_ctor_fn!(
    pop_state_event_ctor,
    "PopStateEvent",
    |vm, host, init, obj| {
        field_val!(vm, host, init, obj, "state", Value::NULL);
    }
);
event_ctor_fn!(
    hash_change_event_ctor,
    "HashChangeEvent",
    |vm, host, init, obj| {
        field_str!(vm, host, init, obj, "oldURL", "");
        field_str!(vm, host, init, obj, "newURL", "");
    }
);
event_ctor_fn!(message_event_ctor, "MessageEvent", |vm, host, init, obj| {
    field_val!(vm, host, init, obj, "data", Value::NULL);
    field_str!(vm, host, init, obj, "origin", "");
    field_str!(vm, host, init, obj, "lastEventId", "");
    field_val!(vm, host, init, obj, "source", Value::NULL);
    field_val!(vm, host, init, obj, "ports", Value::NULL);
});
event_ctor_fn!(storage_event_ctor, "StorageEvent", |vm, host, init, obj| {
    field_val!(vm, host, init, obj, "key", Value::NULL);
    field_val!(vm, host, init, obj, "oldValue", Value::NULL);
    field_val!(vm, host, init, obj, "newValue", Value::NULL);
    field_str!(vm, host, init, obj, "url", "");
    field_val!(vm, host, init, obj, "storageArea", Value::NULL);
});
event_ctor_fn!(
    page_transition_event_ctor,
    "PageTransitionEvent",
    |vm, host, init, obj| {
        field_bool!(vm, host, init, obj, "persisted", false);
    }
);
event_ctor_fn!(
    promise_rejection_event_ctor,
    "PromiseRejectionEvent",
    |vm, host, init, obj| {
        field_val!(vm, host, init, obj, "promise", Value::NULL);
        field_val!(vm, host, init, obj, "reason", Value::UNDEFINED);
    }
);
event_ctor_fn!(
    clipboard_event_ctor,
    "ClipboardEvent",
    |vm, host, init, obj| {
        field_val!(vm, host, init, obj, "clipboardData", Value::NULL);
    }
);
event_ctor_fn!(
    before_unload_event_ctor,
    "BeforeUnloadEvent",
    |_vm, _host, _init, _obj| {}
);
event_ctor_fn!(
    media_query_list_event_ctor,
    "MediaQueryListEvent",
    |vm, host, init, obj| {
        field_str!(vm, host, init, obj, "media", "");
        field_bool!(vm, host, init, obj, "matches", false);
    }
);
event_ctor_fn!(submit_event_ctor, "SubmitEvent", |vm, host, init, obj| {
    field_val!(vm, host, init, obj, "submitter", Value::NULL);
});

fn arg_nullable_num(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<Value, JsError> {
    let value = arg(args, index);
    if value.is_undefined() || value.is_null() {
        return Ok(Value::NULL);
    }
    Ok(Value::from_number(value_to_number(vm, host, value)?))
}

fn init_device_event_header(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    name: &str,
) -> Result<ObjectId, JsError> {
    if args.is_empty() {
        return Err(type_error(&format!(
            "Failed to execute '{name}': 1 argument required, but only 0 present."
        )));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(obj);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    Ok(obj)
}

pub(super) fn device_orientation_init(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = init_device_event_header(vm, host, this, args, "initDeviceOrientationEvent")?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    for (name, index) in [("alpha", 3usize), ("beta", 4), ("gamma", 5)] {
        let value = arg_nullable_num(vm, host, args, index)?;
        define_prop(vm, host, obj, name, value);
    }
    let absolute = bool_val(to_bool(vm, arg(args, 6)));
    define_prop(vm, host, obj, "absolute", absolute);
    Ok(Value::UNDEFINED)
}

pub(super) fn device_motion_init(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = init_device_event_header(vm, host, this, args, "initDeviceMotionEvent")?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    for (name, index) in [
        ("acceleration", 3usize),
        ("accelerationIncludingGravity", 4),
        ("rotationRate", 5),
    ] {
        let value = arg(args, index);
        let value = if value.is_undefined() {
            Value::NULL
        } else {
            value
        };
        define_prop(vm, host, obj, name, value);
    }
    let interval = Value::from_number(init_arg_num(vm, host, args, 6)?);
    define_prop(vm, host, obj, "interval", interval);
    Ok(Value::UNDEFINED)
}

// DataTransfer, DataTransferItemList and FileList

fn normalize_dt_format(format: &str) -> String {
    match format.to_ascii_lowercase().as_str() {
        "text" => "text/plain".to_owned(),
        "url" => "text/uri-list".to_owned(),
        other => other.to_owned(),
    }
}

fn sync_filelist(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, list: ObjectId) -> Result<(), JsError> {
    let files = get_hidden(vm, host, list, "__ks_files")?;
    let len = array_len(vm, host, files);
    define_prop(vm, host, list, "length", Value::from_u32(len as u32));
    for index in 0..len {
        let item = get_element(vm, host, files, Value::from_i32(index as i32))?;
        define_prop(vm, host, list, &index.to_string(), item);
    }
    Ok(())
}

fn new_filelist(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    files: Value,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "FileList")?;
    let obj = new_object_with_proto(vm, proto);
    define_hidden(vm, host, obj, "__ks_files", files);
    sync_filelist(vm, host, obj)?;
    Ok(obj)
}

fn file_list_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let files = get_hidden(vm, host, obj, "__ks_files")?;
    let len = array_len(vm, host, files);
    let index = value_to_number(vm, host, arg(args, 0)).unwrap_or(-1.0) as i64;
    if index < 0 || index as usize >= len {
        return Ok(Value::NULL);
    }
    get_element(vm, host, files, Value::from_i32(index as i32))
}

fn file_list_iter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let files = get_hidden(vm, host, obj, "__ks_files")?;
    let len = array_len(vm, host, files);
    let mut items = Vec::with_capacity(len);
    for index in 0..len {
        items.push(get_element(vm, host, files, Value::from_i32(index as i32))?);
    }
    make_iterator(vm, host, items)
}

fn dt_data_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<(String, String)>, JsError> {
    let data = get_hidden(vm, host, obj, "__ks_dt_data")?;
    let len = array_len(vm, host, data);
    let mut out = Vec::with_capacity(len);
    for index in 0..len {
        let pair = get_element(vm, host, data, Value::from_i32(index as i32))?;
        let fmt_val = get_element(vm, host, pair, Value::from_i32(0))?;
        let data_val = get_element(vm, host, pair, Value::from_i32(1))?;
        let fmt = value_to_string(vm, host, fmt_val)?;
        let text = value_to_string(vm, host, data_val)?;
        out.push((fmt, text));
    }
    Ok(out)
}

fn dt_store_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    entries: &[(String, String)],
) -> Result<(), JsError> {
    let mut pairs = Vec::with_capacity(entries.len());
    for (fmt, text) in entries {
        let fmt_val = str_value(vm, fmt);
        let text_val = str_value(vm, text);
        pairs.push(make_js_array(vm, host, &[fmt_val, text_val], None));
    }
    let array = make_js_array(vm, host, &pairs, None);
    define_hidden(vm, host, obj, "__ks_dt_data", array);
    Ok(())
}

fn dt_files_vec(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<Value>, JsError> {
    let files = get_hidden(vm, host, obj, "__ks_dt_files")?;
    let len = array_len(vm, host, files);
    let mut out = Vec::with_capacity(len);
    for index in 0..len {
        out.push(get_element(vm, host, files, Value::from_i32(index as i32))?);
    }
    Ok(out)
}

fn dt_store_files(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    files: &[Value],
) -> Result<(), JsError> {
    let array = make_js_array(vm, host, files, None);
    define_hidden(vm, host, obj, "__ks_dt_files", array);
    let list_val = get_hidden(vm, host, obj, "__ks_dt_filelist")?;
    if let Some(list) = list_val.as_object() {
        define_hidden(vm, host, list, "__ks_files", array);
        sync_filelist(vm, host, list)?;
    }
    Ok(())
}

fn dt_owner_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<ObjectId, JsError> {
    let items = this_obj(this)?;
    let owner = get_hidden(vm, host, items, "__ks_dt_owner")?;
    owner
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))
}

pub(super) fn data_transfer_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "DataTransfer")?;
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "dropEffect", "none");
    define_str_prop(vm, host, obj, "effectAllowed", "all");
    let data = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_dt_data", data);
    let files = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_dt_files", files);
    let filelist = new_filelist(vm, host, files)?;
    define_hidden(
        vm,
        host,
        obj,
        "__ks_dt_filelist",
        Value::from_object(filelist),
    );
    let items_proto = proto_of_global(vm, host, "DataTransferItemList")?;
    let items = new_object_with_proto(vm, items_proto);
    define_hidden(vm, host, items, "__ks_dt_owner", Value::from_object(obj));
    define_hidden(vm, host, obj, "__ks_dt_items", Value::from_object(items));
    Ok(Value::from_object(obj))
}

fn dt_items_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    get_hidden(vm, host, obj, "__ks_dt_items")
}

fn dt_files_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    get_hidden(vm, host, obj, "__ks_dt_filelist")
}

fn dt_types_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let files = get_hidden(vm, host, obj, "__ks_dt_files")?;
    let entries = dt_data_entries(vm, host, obj)?;
    let mut seen: Vec<String> = Vec::new();
    let mut items: Vec<Value> = Vec::new();
    if array_len(vm, host, files) > 0 {
        seen.push("Files".to_owned());
        items.push(str_value(vm, "Files"));
    }
    for (fmt, _) in entries {
        if seen.contains(&fmt) {
            continue;
        }
        seen.push(fmt.clone());
        items.push(str_value(vm, &fmt));
    }
    Ok(make_js_array(vm, host, &items, None))
}

fn dt_set_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let format = normalize_dt_format(&arg_string(vm, host, args, 0)?);
    let data = arg_string(vm, host, args, 1)?;
    let mut entries = dt_data_entries(vm, host, obj)?;
    if let Some(entry) = entries.iter_mut().find(|(f, _)| *f == format) {
        entry.1 = data;
    } else {
        entries.push((format, data));
    }
    dt_store_data(vm, host, obj, &entries)?;
    Ok(Value::UNDEFINED)
}

fn dt_get_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let format = normalize_dt_format(&arg_string(vm, host, args, 0)?);
    let entries = dt_data_entries(vm, host, obj)?;
    let text = entries
        .iter()
        .find(|(f, _)| *f == format)
        .map(|(_, text)| text.clone())
        .unwrap_or_default();
    Ok(str_value(vm, &text))
}

fn dt_clear_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let mut entries = dt_data_entries(vm, host, obj)?;
    let format = arg(args, 0);
    if format.is_undefined() || format.is_null() {
        entries.clear();
    } else {
        let normalized = normalize_dt_format(&arg_string(vm, host, args, 0)?);
        entries.retain(|(f, _)| *f != normalized);
    }
    dt_store_data(vm, host, obj, &entries)?;
    Ok(Value::UNDEFINED)
}

fn dt_set_drag_image(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn dt_items_length_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let owner = dt_owner_of(vm, host, this)?;
    let files = dt_files_vec(vm, host, owner)?;
    let entries = dt_data_entries(vm, host, owner)?;
    Ok(Value::from_u32((files.len() + entries.len()) as u32))
}

fn dt_items_add(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let owner = dt_owner_of(vm, host, this)?;
    let first = arg(args, 0);
    if first.is_object() && arg(args, 1).is_undefined() {
        let mut files = dt_files_vec(vm, host, owner)?;
        files.push(first);
        dt_store_files(vm, host, owner, &files)?;
        return Ok(Value::NULL);
    }
    let text = arg_string(vm, host, args, 0)?;
    let raw_type = if arg(args, 1).is_undefined() {
        "text/plain".to_owned()
    } else {
        arg_string(vm, host, args, 1)?
    };
    let format = normalize_dt_format(&raw_type);
    let mut entries = dt_data_entries(vm, host, owner)?;
    entries.push((format, text));
    dt_store_data(vm, host, owner, &entries)?;
    Ok(Value::NULL)
}

fn dt_items_remove(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let owner = dt_owner_of(vm, host, this)?;
    let index = value_to_number(vm, host, arg(args, 0)).unwrap_or(-1.0) as i64;
    if index < 0 {
        return Ok(Value::UNDEFINED);
    }
    let mut files = dt_files_vec(vm, host, owner)?;
    let index = index as usize;
    if index < files.len() {
        files.remove(index);
        dt_store_files(vm, host, owner, &files)?;
        return Ok(Value::UNDEFINED);
    }
    let mut entries = dt_data_entries(vm, host, owner)?;
    let data_index = index - files.len();
    if data_index < entries.len() {
        entries.remove(data_index);
        dt_store_data(vm, host, owner, &entries)?;
    }
    Ok(Value::UNDEFINED)
}

fn dt_items_clear(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let owner = dt_owner_of(vm, host, this)?;
    dt_store_files(vm, host, owner, &[])?;
    dt_store_data(vm, host, owner, &[])?;
    Ok(Value::UNDEFINED)
}

pub(super) fn install_data_transfer(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let file_list_proto = make_proto(vm, None);
    install_ctor(vm, host, "FileList", file_list_proto, illegal_constructor);
    install_method(vm, host, file_list_proto, "item", file_list_item);
    install_symbol_method(vm, host, file_list_proto, "iterator", file_list_iter);

    let items_proto = make_proto(vm, None);
    install_ctor(
        vm,
        host,
        "DataTransferItemList",
        items_proto,
        illegal_constructor,
    );
    install_accessor(
        vm,
        host,
        items_proto,
        "length",
        Some(dt_items_length_get),
        None,
    );
    install_method(vm, host, items_proto, "add", dt_items_add);
    install_method(vm, host, items_proto, "remove", dt_items_remove);
    install_method(vm, host, items_proto, "clear", dt_items_clear);

    let proto = make_proto(vm, None);
    install_ctor(vm, host, "DataTransfer", proto, data_transfer_ctor);
    install_accessor(vm, host, proto, "items", Some(dt_items_get), None);
    install_accessor(vm, host, proto, "files", Some(dt_files_get), None);
    install_accessor(vm, host, proto, "types", Some(dt_types_get), None);
    install_method(vm, host, proto, "setData", dt_set_data);
    install_method(vm, host, proto, "getData", dt_get_data);
    install_method(vm, host, proto, "clearData", dt_clear_data);
    install_method(vm, host, proto, "setDragImage", dt_set_drag_image);
}

// EventSource

fn event_source_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn sse_block_event(block: &str) -> Option<(String, String, String)> {
    let mut data = Vec::new();
    let mut event_type = String::new();
    let mut last_id = String::new();
    for line in block.split('\n') {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, raw_value) = line.split_once(':').unwrap_or((line, ""));
        let value = raw_value.strip_prefix(' ').unwrap_or(raw_value);
        match field {
            "data" => data.push(value),
            "event" => event_type = value.to_owned(),
            "id" => last_id = value.to_owned(),
            _ => {}
        }
    }
    if data.is_empty() {
        return None;
    }
    let kind = if event_type.is_empty() {
        "message".to_owned()
    } else {
        event_type
    };
    Some((kind, data.join("\n"), last_id))
}

fn sse_take_events(buffer: &mut String) -> Vec<(String, String, String)> {
    let normalized = buffer.replace("\r\n", "\n").replace('\r', "\n");
    let mut events = Vec::new();
    let mut rest = normalized.as_str();
    while let Some(index) = rest.find("\n\n") {
        if let Some(event) = sse_block_event(&rest[..index]) {
            events.push(event);
        }
        rest = &rest[index + 2..];
    }
    *buffer = rest.to_owned();
    events
}

fn dispatch_event_source_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    es_obj: ObjectId,
    kind: &str,
    data: &str,
    origin: &str,
    last_id: &str,
) {
    let event = create_event_obj(vm, host, "MessageEvent", kind, false, false);
    if let Some(event_id) = event.as_object() {
        let data_val = str_value(vm, data);
        let origin_val = str_value(vm, origin);
        let last_val = str_value(vm, last_id);
        let event_val = Value::from_object(event_id);
        let _ = set_prop_named(vm, host, event_val, "data", data_val);
        let _ = set_prop_named(vm, host, event_val, "origin", origin_val);
        let _ = set_prop_named(vm, host, event_val, "lastEventId", last_val);
    }
    let _ = dispatch_object_event(vm, host, es_obj, event);
}

fn event_source_response_content_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    response: Value,
) -> String {
    let Ok(headers_val) = get_prop_named(vm, host, response, "headers") else {
        return String::new();
    };
    let Some(headers_id) = headers_val.as_object() else {
        return String::new();
    };
    headers_entries(vm, host, headers_id)
        .ok()
        .and_then(|pairs| {
            pairs
                .into_iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v)
        })
        .unwrap_or_default()
}

fn event_source_deliver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let key = format!("__ks_es_{magic}");
    let Ok(es_val) = registry_get(vm, host, &key) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(es_obj) = es_val.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let closed = get_hidden(vm, host, es_obj, "__ks_closed")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    if closed {
        return Ok(Value::UNDEFINED);
    }
    let response = arg(args, 0);
    let status = get_prop_named(vm, host, response, "status")
        .ok()
        .and_then(|value| value_to_number(vm, host, value).ok())
        .unwrap_or(0.0) as u16;
    let content_type = event_source_response_content_type(vm, host, response).to_ascii_lowercase();
    let valid = status == 200 && content_type.trim().starts_with("text/event-stream");
    if !valid {
        let _ = set_prop_named(
            vm,
            host,
            Value::from_object(es_obj),
            "readyState",
            Value::from_i32(2),
        );
        let error = create_event_obj(vm, host, "Event", "error", false, false);
        let _ = dispatch_object_event(vm, host, es_obj, error);
        return Ok(Value::UNDEFINED);
    }
    let opened = get_hidden(vm, host, es_obj, "__ks_es_open")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    if !opened {
        let _ = set_hidden(vm, host, es_obj, "__ks_es_open", Value::TRUE);
        let _ = set_prop_named(
            vm,
            host,
            Value::from_object(es_obj),
            "readyState",
            Value::from_i32(1),
        );
        let open = create_event_obj(vm, host, "Event", "open", false, false);
        let _ = dispatch_object_event(vm, host, es_obj, open);
    }
    let bytes = response
        .as_object()
        .and_then(|id| get_hidden(vm, host, id, "__ks_body_bytes").ok())
        .and_then(|value| js_array_to_bytes(vm, host, value).ok())
        .unwrap_or_default();
    let mut buffer = get_hidden_string(vm, host, es_obj, "__ks_sse_buffer")
        .ok()
        .flatten()
        .unwrap_or_default();
    buffer.push_str(&String::from_utf8_lossy(&bytes));
    let events = sse_take_events(&mut buffer);
    let buffer_val = str_value(vm, &buffer);
    let _ = set_hidden(vm, host, es_obj, "__ks_sse_buffer", buffer_val);
    let origin = get_hidden_string(vm, host, es_obj, "__ks_es_origin")
        .ok()
        .flatten()
        .unwrap_or_default();
    for (kind, data, last_id) in events {
        dispatch_event_source_message(vm, host, es_obj, &kind, &data, &origin, &last_id);
    }
    Ok(Value::UNDEFINED)
}

fn event_source_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = arg_string(vm, host, args, 0)?;
    let Some((url, origin)) = with_state(|s| {
        s.resolve_url(&raw)
            .map(|parsed| (parsed.to_string(), parsed.origin().ascii_serialization()))
    }) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            &format!("EventSource constructor: '{raw}' is not a valid URL."),
        ));
    };
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "EventSource constructor: scheme must be http or https",
        ));
    }
    let init = arg(args, 1);
    let with_credentials = get_prop_bool(vm, host, init, "withCredentials");
    let proto = proto_of_global(vm, host, "EventSource")?;
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "url", &url);
    define_prop(vm, host, obj, "withCredentials", bool_val(with_credentials));
    define_prop(vm, host, obj, "readyState", Value::from_i32(0));
    for name in ["onopen", "onmessage", "onerror"] {
        define_prop(vm, host, obj, name, Value::NULL);
    }
    define_hidden(vm, host, obj, "__ks_closed", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_es_open", Value::FALSE);
    define_hidden_str(vm, host, obj, "__ks_sse_buffer", "");
    define_hidden_str(vm, host, obj, "__ks_es_origin", &origin);
    let id = with_state_mut(|s| {
        s.next_fetch_id = s.next_fetch_id.wrapping_add(1).max(1);
        s.next_fetch_id
    });
    let key = format!("__ks_es_{}", id & 0xffff);
    registry_set(vm, host, &key, Value::from_object(obj))?;
    let resolver_atom = vm.intern("__ks_eventSourceDeliver");
    let resolve_fn =
        vm.register_magic_native(resolver_atom, event_source_deliver, (id & 0xffff) as u16);
    let reject_atom = vm.intern("__ks_eventSourceReject");
    let reject_fn = vm.register_native(reject_atom, event_source_noop);
    let credentials = if with_credentials {
        "include"
    } else {
        "same-origin"
    };
    let headers = vec![
        ("accept".to_owned(), "text/event-stream".to_owned()),
        (
            "x-kitesurf-resource-type".to_owned(),
            "EventSource".to_owned(),
        ),
        ("x-kitesurf-credentials".to_owned(), credentials.to_owned()),
        ("x-kitesurf-mode".to_owned(), "cors".to_owned()),
        ("x-kitesurf-redirect".to_owned(), "follow".to_owned()),
    ];
    with_state_mut(|s| {
        s.pending_fetches.push(PendingFetch {
            id,
            url,
            method: "GET".to_owned(),
            headers,
            body: Vec::new(),
            resolve_fn,
            reject_fn,
            emitted: false,
        });
    });
    Ok(Value::from_object(obj))
}

fn event_source_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let _ = set_hidden(vm, host, obj, "__ks_closed", Value::TRUE);
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(2));
    Ok(Value::UNDEFINED)
}

pub(super) fn install_event_source(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    let ctor = install_ctor(vm, host, "EventSource", proto, event_source_ctor);
    install_method(vm, host, proto, "close", event_source_close);
    for (name, value) in [("CONNECTING", 0), ("OPEN", 1), ("CLOSED", 2)] {
        install_data(
            vm,
            host,
            ctor,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            proto,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }
}

pub(super) fn event_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event_type = if args.is_empty() {
        String::new()
    } else {
        value_to_string(vm, host, arg(args, 0))?
    };
    let init = arg(args, 1);
    let bubbles = init_bool(vm, host, init, "bubbles", false)?;
    let cancelable = init_bool(vm, host, init, "cancelable", false)?;
    let composed = init_bool(vm, host, init, "composed", false)?;
    let obj = new_event_base(vm, host, "Event", &event_type, bubbles, cancelable)?;
    if composed {
        define_prop(vm, host, obj, "composed", Value::TRUE);
    }
    Ok(Value::from_object(obj))
}

pub(super) fn install_event_class(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    parent_proto: Option<ObjectId>,
    ctor: NativeFnPtr,
) -> ObjectId {
    let proto = make_proto(vm, parent_proto);
    install_ctor(vm, host, name, proto, ctor);
    proto
}

fn modifier_state_field(key: &str) -> Option<&'static str> {
    match key {
        "Control" => Some("ctrlKey"),
        "Shift" => Some("shiftKey"),
        "Alt" => Some("altKey"),
        "Meta" => Some("metaKey"),
        "AltGraph" => Some("modifierAltGraph"),
        "CapsLock" => Some("modifierCapsLock"),
        "Fn" => Some("modifierFn"),
        "FnLock" => Some("modifierFnLock"),
        "NumLock" => Some("modifierNumLock"),
        "ScrollLock" => Some("modifierScrollLock"),
        "Symbol" => Some("modifierSymbol"),
        "SymbolLock" => Some("modifierSymbolLock"),
        "OS" => Some("modifierOS"),
        "Super" => Some("modifierSuper"),
        "Hyper" => Some("modifierHyper"),
        "Accel" => Some("modifierAccel"),
        _ => None,
    }
}

fn get_modifier_state_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    base: NativeFnPtr,
    ctor: &str,
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(&format!(
            "Failed to execute 'getModifierState' on '{ctor}': 1 argument required, only 0 present."
        )));
    }
    let key = arg_string(vm, host, args, 0)?;
    if matches!(key.as_str(), "Control" | "Shift" | "Alt" | "Meta") {
        return base(vm, host, this, args);
    }
    let Some(field) = modifier_state_field(&key) else {
        return Ok(Value::FALSE);
    };
    let value = get_prop_named(vm, host, this, field)?;
    Ok(bool_val(to_bool(vm, value)))
}

fn mouse_get_modifier_state_spec(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    get_modifier_state_impl(vm, host, this, args, mouse_get_modifier_state, "MouseEvent")
}

fn keyboard_get_modifier_state_spec(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    get_modifier_state_impl(
        vm,
        host,
        this,
        args,
        keyboard_get_modifier_state,
        "KeyboardEvent",
    )
}

fn synthetic_click(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    if node_has_attr(node, "disabled") {
        return Ok(Value::UNDEFINED);
    }
    let event = create_event_obj(vm, host, "PointerEvent", "click", true, true);
    if event.is_object() {
        let _ = set_prop_named(vm, host, event, "detail", Value::from_i32(0));
        let _ = set_prop_named(vm, host, event, "isTrusted", Value::FALSE);
        let _ = set_prop_named(vm, host, event, "pointerId", Value::from_i32(-1));
        let _ = set_prop_named(vm, host, event, "composed", Value::TRUE);
    }
    let target_val = wrap_node_value(vm, node);
    let _ = dispatch_event_core(
        vm,
        host,
        crate::events::TargetKey::Node(node),
        target_val,
        event,
    );
    Ok(Value::UNDEFINED)
}

pub(super) fn install_events(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let event_proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.event = Some(event_proto));
    let event_ctor_id = install_ctor(vm, host, "Event", event_proto, event_ctor);
    install_method(
        vm,
        host,
        event_proto,
        "preventDefault",
        event_prevent_default,
    );
    install_method(
        vm,
        host,
        event_proto,
        "stopPropagation",
        event_stop_propagation,
    );
    install_method(
        vm,
        host,
        event_proto,
        "stopImmediatePropagation",
        event_stop_immediate_propagation,
    );
    install_method(vm, host, event_proto, "composedPath", event_composed_path);
    install_method(vm, host, event_proto, "initEvent", event_init_event);
    install_accessor(
        vm,
        host,
        event_proto,
        "cancelBubble",
        Some(event_cancel_bubble_getter),
        Some(event_cancel_bubble_setter),
    );
    install_accessor(
        vm,
        host,
        event_proto,
        "returnValue",
        Some(event_return_value_getter),
        Some(event_return_value_setter),
    );
    for (name, value) in [
        ("NONE", 0),
        ("CAPTURING_PHASE", 1),
        ("AT_TARGET", 2),
        ("BUBBLING_PHASE", 3),
    ] {
        install_data(
            vm,
            host,
            event_ctor_id,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            event_proto,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }

    let custom_proto = install_event_class(
        vm,
        host,
        "CustomEvent",
        Some(event_proto),
        custom_event_ctor,
    );
    install_method(
        vm,
        host,
        custom_proto,
        "initCustomEvent",
        custom_event_init_custom_event,
    );
    with_state_mut(|s| s.protos.custom_event = Some(custom_proto));

    let ui_proto = install_event_class(vm, host, "UIEvent", Some(event_proto), ui_event_ctor);
    install_method(vm, host, ui_proto, "initUIEvent", ui_event_init_ui_event);
    with_state_mut(|s| s.protos.ui_event = Some(ui_proto));

    let mouse_proto = install_event_class(vm, host, "MouseEvent", Some(ui_proto), mouse_event_ctor);
    install_method(
        vm,
        host,
        mouse_proto,
        "getModifierState",
        mouse_get_modifier_state_spec,
    );
    install_method(
        vm,
        host,
        mouse_proto,
        "initMouseEvent",
        mouse_event_init_mouse_event,
    );
    with_state_mut(|s| s.protos.mouse_event = Some(mouse_proto));

    let keyboard_proto = install_event_class(
        vm,
        host,
        "KeyboardEvent",
        Some(ui_proto),
        keyboard_event_ctor,
    );
    install_method(
        vm,
        host,
        keyboard_proto,
        "getModifierState",
        keyboard_get_modifier_state_spec,
    );
    install_method(
        vm,
        host,
        keyboard_proto,
        "initKeyboardEvent",
        keyboard_event_init_keyboard_event,
    );
    with_state_mut(|s| s.protos.keyboard_event = Some(keyboard_proto));

    let focus_proto = install_event_class(vm, host, "FocusEvent", Some(ui_proto), focus_event_ctor);
    with_state_mut(|s| s.protos.focus_event = Some(focus_proto));

    let input_proto = install_event_class(vm, host, "InputEvent", Some(ui_proto), input_event_ctor);
    with_state_mut(|s| s.protos.input_event = Some(input_proto));

    let pointer_proto = install_event_class(
        vm,
        host,
        "PointerEvent",
        Some(mouse_proto),
        pointer_event_ctor,
    );
    install_method(
        vm,
        host,
        pointer_proto,
        "getModifierState",
        mouse_get_modifier_state_spec,
    );
    with_state_mut(|s| s.protos.pointer_event = Some(pointer_proto));

    install_event_class(vm, host, "WheelEvent", Some(mouse_proto), wheel_event_ctor);
    install_event_class(vm, host, "DragEvent", Some(mouse_proto), drag_event_ctor);
    let orientation_proto = install_event_class(
        vm,
        host,
        "DeviceOrientationEvent",
        Some(event_proto),
        device_orientation_event_ctor,
    );
    install_method(
        vm,
        host,
        orientation_proto,
        "initDeviceOrientationEvent",
        device_orientation_init,
    );
    let motion_proto = install_event_class(
        vm,
        host,
        "DeviceMotionEvent",
        Some(event_proto),
        device_motion_event_ctor,
    );
    install_method(
        vm,
        host,
        motion_proto,
        "initDeviceMotionEvent",
        device_motion_init,
    );
    install_event_class(vm, host, "TouchEvent", Some(ui_proto), touch_event_ctor);
    install_event_class(
        vm,
        host,
        "CompositionEvent",
        Some(ui_proto),
        composition_event_ctor,
    );
    install_event_class(vm, host, "TextEvent", Some(ui_proto), text_event_ctor);
    install_event_class(
        vm,
        host,
        "AnimationEvent",
        Some(event_proto),
        animation_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "TransitionEvent",
        Some(event_proto),
        transition_event_ctor,
    );
    install_event_class(vm, host, "ErrorEvent", Some(event_proto), error_event_ctor);
    install_event_class(
        vm,
        host,
        "ProgressEvent",
        Some(event_proto),
        progress_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "PopStateEvent",
        Some(event_proto),
        pop_state_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "HashChangeEvent",
        Some(event_proto),
        hash_change_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "MessageEvent",
        Some(event_proto),
        message_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "StorageEvent",
        Some(event_proto),
        storage_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "PageTransitionEvent",
        Some(event_proto),
        page_transition_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "PromiseRejectionEvent",
        Some(event_proto),
        promise_rejection_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "ClipboardEvent",
        Some(event_proto),
        clipboard_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "BeforeUnloadEvent",
        Some(event_proto),
        before_unload_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "MediaQueryListEvent",
        Some(event_proto),
        media_query_list_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "SubmitEvent",
        Some(event_proto),
        submit_event_ctor,
    );
    install_event_class(
        vm,
        host,
        "GamepadEvent",
        Some(event_proto),
        gamepad_event_ctor,
    );
    for (proto, tag) in [
        (event_proto, "Event"),
        (custom_proto, "CustomEvent"),
        (ui_proto, "UIEvent"),
        (mouse_proto, "MouseEvent"),
        (keyboard_proto, "KeyboardEvent"),
        (focus_proto, "FocusEvent"),
        (input_proto, "InputEvent"),
        (pointer_proto, "PointerEvent"),
    ] {
        let tag_val = str_value(vm, tag);
        install_symbol_data(vm, host, proto, "toStringTag", tag_val);
    }
    for (ctor_name, tag) in [
        ("ErrorEvent", "ErrorEvent"),
        ("MessageEvent", "MessageEvent"),
        ("WheelEvent", "WheelEvent"),
        ("DragEvent", "DragEvent"),
        ("TouchEvent", "TouchEvent"),
        ("CompositionEvent", "CompositionEvent"),
        ("TextEvent", "TextEvent"),
        ("AnimationEvent", "AnimationEvent"),
        ("TransitionEvent", "TransitionEvent"),
        ("ProgressEvent", "ProgressEvent"),
        ("PopStateEvent", "PopStateEvent"),
        ("HashChangeEvent", "HashChangeEvent"),
        ("StorageEvent", "StorageEvent"),
        ("PageTransitionEvent", "PageTransitionEvent"),
        ("PromiseRejectionEvent", "PromiseRejectionEvent"),
        ("ClipboardEvent", "ClipboardEvent"),
        ("BeforeUnloadEvent", "BeforeUnloadEvent"),
        ("MediaQueryListEvent", "MediaQueryListEvent"),
        ("SubmitEvent", "SubmitEvent"),
        ("GamepadEvent", "GamepadEvent"),
        ("DeviceOrientationEvent", "DeviceOrientationEvent"),
        ("DeviceMotionEvent", "DeviceMotionEvent"),
    ] {
        if let Some(proto) = proto_of_global(vm, host, ctor_name).ok().flatten() {
            let tag_val = str_value(vm, tag);
            install_symbol_data(vm, host, proto, "toStringTag", tag_val);
        }
    }
    install_platform_event_overrides(vm, host);
    if let Some(html_element) = proto_of_global(vm, host, "HTMLElement").ok().flatten() {
        install_method(vm, host, html_element, "click", synthetic_click);
    }
}
