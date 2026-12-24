// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Event class constructors, constructor macros and the event prototype installer.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{NativeFnPtr, Vm};

use crate::state::{
    install_accessor, install_ctor, install_data, install_method, make_proto, with_state_mut,
};

use super::helpers::{
    arg, bool_val, define_prop, install_symbol_data, proto_of_global, str_value, value_to_string,
};
use super::event_init::{
    init_bool, init_number, init_string, init_ui_event_fields, init_value, new_event_base,
};
use super::event_core::{
    custom_event_init_custom_event, event_cancel_bubble_getter, event_cancel_bubble_setter,
    event_composed_path, event_init_event, event_prevent_default, event_return_value_getter,
    event_return_value_setter, event_stop_immediate_propagation, event_stop_propagation,
    keyboard_event_init_keyboard_event, keyboard_get_modifier_state, mouse_event_init_mouse_event,
    mouse_get_modifier_state, ui_event_init_ui_event,
};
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

macro_rules! event_ctor_fn {
    ($name:ident, $kind:literal, |$vm:ident, $host:ident, $init:ident, $obj:ident| $($body:tt)*) => {
        fn $name(
            $vm: &mut Vm,
            $host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let event_type = if args.is_empty() {
                String::new()
            } else {
                value_to_string($vm, $host, arg(args, 0))?
            };
            let $init = arg(args, 1);
            let bubbles = init_bool($vm, $host, $init, "bubbles", false)?;
            let cancelable = init_bool($vm, $host, $init, "cancelable", false)?;
            let $obj = new_event_base($vm, $host, $kind, &event_type, bubbles, cancelable)?;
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
    field_val!(vm, host, init, obj, "dataTransfer", Value::NULL);
});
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
        mouse_get_modifier_state,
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
        keyboard_get_modifier_state,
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
        mouse_get_modifier_state,
    );
    with_state_mut(|s| s.protos.pointer_event = Some(pointer_proto));

    install_event_class(vm, host, "WheelEvent", Some(mouse_proto), wheel_event_ctor);
    install_event_class(vm, host, "DragEvent", Some(mouse_proto), drag_event_ctor);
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
    ] {
        if let Some(proto) = proto_of_global(vm, host, ctor_name).ok().flatten() {
            let tag_val = str_value(vm, tag);
            install_symbol_data(vm, host, proto, "toStringTag", tag_val);
        }
    }
    install_platform_event_overrides(vm, host);
}
