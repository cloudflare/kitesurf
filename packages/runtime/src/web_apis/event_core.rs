// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Event instance methods, init methods and modifier-state queries.

use wave_layout::geometry::PhysicalPoint;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{make_js_array, type_error, with_state_mut};

use super::helpers::{
    arg, arg_string, bool_val, get_hidden, get_prop_named, set_hidden, set_prop_named, str_value,
    this_obj, to_bool, value_to_number,
};
use super::event_init::{init_arg_num, validate_view_value};
use super::event_dispatch::event_hidden_flag;

/// Returns the pseudo-element selector at a viewport point, or null when no pseudo box hits.
pub(super) fn pseudo_kind_at_point(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = value_to_number(vm, host, arg(args, 0)).unwrap_or(f64::NAN);
    let y = value_to_number(vm, host, arg(args, 1)).unwrap_or(f64::NAN);
    if !x.is_finite() || !y.is_finite() {
        return Ok(Value::NULL);
    }
    let kind = with_state_mut(|s| {
        let scroll_x = s.scroll_x as f32;
        let scroll_y = s.scroll_y as f32;
        let page = &mut s.page;
        page.layout.set_page_scroll(scroll_x, scroll_y);
        page.ensure_layout();
        let hit = page.layout.hit_test(PhysicalPoint {
            x: x as f32,
            y: y as f32,
        })?;
        match page.layout.hit_pseudo(hit)? {
            style::selector_parser::PseudoElement::Before => Some("::before"),
            style::selector_parser::PseudoElement::After => Some("::after"),
            style::selector_parser::PseudoElement::Marker => Some("::marker"),
            _ => None,
        }
    });
    Ok(match kind {
        Some(selector) => str_value(vm, selector),
        None => Value::NULL,
    })
}

pub(super) fn event_prevent_default(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _obj = this_obj(this)?;
    let cancelable = get_prop_named(vm, host, this, "cancelable")?;
    if to_bool(vm, cancelable) {
        let _ = set_prop_named(vm, host, this, "defaultPrevented", Value::TRUE);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn event_stop_propagation(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_stopPropagation", Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn event_stop_immediate_propagation(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_stopPropagation", Value::TRUE)?;
    set_hidden(vm, host, obj, "__ks_stopImmediatePropagation", Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn event_composed_path(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let path = get_hidden(vm, host, obj, "__ks_path")?;
    if path.is_object() {
        return Ok(path);
    }
    Ok(make_js_array(vm, host, &[], None))
}

pub(super) fn apply_init_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    obj: ObjectId,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> Result<(), JsError> {
    let type_val = str_value(vm, event_type);
    let _ = set_prop_named(vm, host, this, "type", type_val);
    let _ = set_prop_named(vm, host, this, "bubbles", bool_val(bubbles));
    let _ = set_prop_named(vm, host, this, "cancelable", bool_val(cancelable));
    let _ = set_prop_named(vm, host, this, "defaultPrevented", Value::FALSE);
    let _ = set_prop_named(vm, host, this, "target", Value::NULL);
    let _ = set_prop_named(vm, host, this, "srcElement", Value::NULL);
    let _ = set_prop_named(vm, host, this, "currentTarget", Value::NULL);
    let _ = set_prop_named(vm, host, this, "eventPhase", Value::from_i32(0));
    set_hidden(vm, host, obj, "__ks_stopPropagation", Value::FALSE)?;
    set_hidden(vm, host, obj, "__ks_stopImmediatePropagation", Value::FALSE)?;
    set_hidden(vm, host, obj, "__ks_dispatching", Value::FALSE)?;
    set_hidden(vm, host, obj, "__ks_initialized", Value::TRUE)?;
    let empty = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_path", empty)?;
    Ok(())
}

pub(super) fn event_init_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initEvent' on 'Event': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn custom_event_init_custom_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initCustomEvent' on 'CustomEvent': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    let detail = if args.len() > 3 && !arg(args, 3).is_undefined() {
        arg(args, 3)
    } else {
        Value::NULL
    };
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    let _ = set_prop_named(vm, host, this, "detail", detail);
    Ok(Value::UNDEFINED)
}

pub(super) fn ui_event_init_ui_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initUIEvent' on 'UIEvent': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    let view = validate_view_value(vm, arg(args, 3))?;
    let _ = set_prop_named(vm, host, this, "view", view);
    let detail = Value::from_number(init_arg_num(vm, host, args, 4)?);
    let _ = set_prop_named(vm, host, this, "detail", detail);
    Ok(Value::UNDEFINED)
}

pub(super) fn mouse_event_init_mouse_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initMouseEvent' on 'MouseEvent': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    let view = validate_view_value(vm, arg(args, 3))?;
    let _ = set_prop_named(vm, host, this, "view", view);
    for (name, index) in [
        ("detail", 4usize),
        ("screenX", 5),
        ("screenY", 6),
        ("clientX", 7),
        ("clientY", 8),
        ("button", 13),
    ] {
        let value = Value::from_number(init_arg_num(vm, host, args, index)?);
        let _ = set_prop_named(vm, host, this, name, value);
    }
    for (name, index) in [
        ("ctrlKey", 9usize),
        ("altKey", 10),
        ("shiftKey", 11),
        ("metaKey", 12),
    ] {
        let value = bool_val(to_bool(vm, arg(args, index)));
        let _ = set_prop_named(vm, host, this, name, value);
    }
    let related = arg(args, 14);
    let related = if related.is_undefined() {
        Value::NULL
    } else {
        related
    };
    let _ = set_prop_named(vm, host, this, "relatedTarget", related);
    Ok(Value::UNDEFINED)
}

pub(super) fn keyboard_event_init_keyboard_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initKeyboardEvent' on 'KeyboardEvent': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    if event_hidden_flag(vm, host, this, "__ks_dispatching") {
        return Ok(Value::UNDEFINED);
    }
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    let view = validate_view_value(vm, arg(args, 3))?;
    let _ = set_prop_named(vm, host, this, "view", view);
    let key = if arg(args, 4).is_undefined() {
        str_value(vm, "")
    } else {
        let s = arg_string(vm, host, args, 4)?;
        str_value(vm, &s)
    };
    let _ = set_prop_named(vm, host, this, "key", key);
    let location = Value::from_number(init_arg_num(vm, host, args, 5)?);
    let _ = set_prop_named(vm, host, this, "location", location);
    let modifiers = if arg(args, 6).is_undefined() {
        String::new()
    } else {
        arg_string(vm, host, args, 6)?
    };
    let tokens: Vec<&str> = modifiers.split_ascii_whitespace().collect();
    let has = |name: &str| tokens.contains(&name);
    for (field, value) in [
        ("ctrlKey", has("Control") || has("Accel")),
        ("altKey", has("Alt")),
        ("shiftKey", has("Shift")),
        ("metaKey", has("Meta")),
    ] {
        let value = bool_val(value);
        let _ = set_prop_named(vm, host, this, field, value);
    }
    let repeat = bool_val(to_bool(vm, arg(args, 7)));
    let _ = set_prop_named(vm, host, this, "repeat", repeat);
    Ok(Value::UNDEFINED)
}

pub(super) fn event_cancel_bubble_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    get_hidden(vm, host, obj, "__ks_stopPropagation")
}

pub(super) fn event_cancel_bubble_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    if to_bool(vm, arg(args, 0)) {
        set_hidden(vm, host, obj, "__ks_stopPropagation", Value::TRUE)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn event_return_value_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _obj = this_obj(this)?;
    let prevented = get_prop_named(vm, host, this, "defaultPrevented")?;
    Ok(bool_val(!to_bool(vm, prevented)))
}

pub(super) fn event_return_value_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let _obj = this_obj(this)?;
    let value = arg(args, 0);
    if !to_bool(vm, value) {
        let cancelable = get_prop_named(vm, host, this, "cancelable")?;
        if to_bool(vm, cancelable) {
            let _ = set_prop_named(vm, host, this, "defaultPrevented", Value::TRUE);
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn mouse_get_modifier_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let key = arg_string(vm, host, args, 0)?;
    let field = match key.as_str() {
        "Control" => "ctrlKey",
        "Shift" => "shiftKey",
        "Alt" => "altKey",
        "Meta" => "metaKey",
        _ => return Ok(Value::FALSE),
    };
    let value = get_prop_named(vm, host, this, field)?;
    Ok(bool_val(to_bool(vm, value)))
}

pub(super) fn keyboard_get_modifier_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let key = arg_string(vm, host, args, 0)?;
    let field = match key.as_str() {
        "Control" => "ctrlKey",
        "Shift" => "shiftKey",
        "Alt" => "altKey",
        "Meta" => "metaKey",
        _ => return Ok(Value::FALSE),
    };
    let value = get_prop_named(vm, host, this, field)?;
    Ok(bool_val(to_bool(vm, value)))
}
