// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Canvas, media, dialog and details element bindings.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, install_method, make_js_array};

use super::event_target::dispatch_simple_event;
use super::helpers::{
    arg_bool, arg_f64, arg_str, arg_u32, attr_bool, attr_string, bool_of, f64_of, get_internal,
    make_plain_object, noop_method, remove_attr_raw, resolve_url_attr, resolved_promise,
    set_attr_raw, set_bool_attr, set_internal, str_value, this_node,
};
use super::macros::{bool_attr_getter, bool_attr_setter};

pub(super) fn canvas_width_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let w = attr_string(vm, node, "width")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(300);
    Ok(Value::from_i32(w))
}
pub(super) fn canvas_width_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_u32(vm, host, args, 0);
    set_attr_raw(vm, node, "width", &n.to_string());
    Ok(Value::UNDEFINED)
}
pub(super) fn canvas_height_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let h = attr_string(vm, node, "height")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(150);
    Ok(Value::from_i32(h))
}
pub(super) fn canvas_height_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_u32(vm, host, args, 0);
    set_attr_raw(vm, node, "height", &n.to_string());
    Ok(Value::UNDEFINED)
}

pub(super) fn context_measure_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = arg_str(vm, host, args, 0);
    let width = text.chars().count() as f64 * 6.0;
    Ok(make_plain_object(
        vm,
        host,
        &[("width", Value::from_number(width))],
    ))
}

pub(super) fn context_get_image_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let w = arg_u32(vm, host, args, 2);
    let h = arg_u32(vm, host, args, 3);
    let data = make_js_array(vm, host, &[], None);
    Ok(make_plain_object(
        vm,
        host,
        &[
            ("width", Value::from_u32(w)),
            ("height", Value::from_u32(h)),
            ("data", data),
        ],
    ))
}

pub(super) fn context_gradient_add_stop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn context_gradient_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = make_plain_object(vm, host, &[]);
    if let Some(id) = obj.as_object() {
        install_method(vm, host, id, "addColorStop", context_gradient_add_stop);
    }
    Ok(obj)
}

pub(super) fn context_return_self(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(this)
}

pub(super) fn canvas_get_context(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ty = arg_str(vm, host, args, 0).to_ascii_lowercase();
    if !ty.starts_with("2d") {
        return Ok(Value::NULL);
    }
    if let Some(cached) = get_internal(vm, host, this, "__ks_ctx_2d")
        && cached.is_object()
    {
        return Ok(cached);
    }
    let fill_style = str_value(vm, "#000000");
    let stroke_style = str_value(vm, "#000000");
    let font = str_value(vm, "10px sans-serif");
    let gco = str_value(vm, "source-over");
    let text_align = str_value(vm, "start");
    let text_baseline = str_value(vm, "alphabetic");
    let line_cap = str_value(vm, "butt");
    let line_join = str_value(vm, "miter");
    let shadow_color = str_value(vm, "rgba(0, 0, 0, 0)");
    let ctx = make_plain_object(
        vm,
        host,
        &[
            ("canvas", this),
            ("fillStyle", fill_style),
            ("strokeStyle", stroke_style),
            ("lineWidth", Value::from_number(1.0)),
            ("font", font),
            ("globalAlpha", Value::from_number(1.0)),
            ("globalCompositeOperation", gco),
            ("textAlign", text_align),
            ("textBaseline", text_baseline),
            ("lineCap", line_cap),
            ("lineJoin", line_join),
            ("shadowBlur", Value::from_number(0.0)),
            ("shadowColor", shadow_color),
        ],
    );
    if let Some(id) = ctx.as_object() {
        for method in [
            "save",
            "restore",
            "scale",
            "rotate",
            "translate",
            "transform",
            "setTransform",
            "resetTransform",
            "clearRect",
            "fillRect",
            "strokeRect",
            "beginPath",
            "closePath",
            "moveTo",
            "lineTo",
            "bezierCurveTo",
            "quadraticCurveTo",
            "arc",
            "arcTo",
            "rect",
            "fill",
            "stroke",
            "clip",
            "fillText",
            "strokeText",
            "drawImage",
            "setLineDash",
        ] {
            install_method(vm, host, id, method, noop_method);
        }
        install_method(vm, host, id, "measureText", context_measure_text);
        install_method(vm, host, id, "getImageData", context_get_image_data);
        install_method(vm, host, id, "createImageData", context_get_image_data);
        install_method(vm, host, id, "createLinearGradient", context_gradient_ctor);
        install_method(vm, host, id, "createRadialGradient", context_gradient_ctor);
        install_method(vm, host, id, "createPattern", context_gradient_ctor);
        install_method(vm, host, id, "getLineDash", context_return_self);
    }
    set_internal(vm, host, this, "__ks_ctx_2d", ctx);
    Ok(ctx)
}

// ---------------------------------------------------------------------------
// HTMLMediaElement / HTMLVideoElement / HTMLAudioElement / HTMLDialogElement / HTMLDetailsElement
// ---------------------------------------------------------------------------

pub(super) fn media_src_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = resolve_url_attr(vm, node, "src");
    Ok(str_value(vm, &src))
}
pub(super) fn media_src_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "src", &value);
    Ok(Value::UNDEFINED)
}
pub(super) fn media_paused_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let paused = get_internal(vm, host, this, "__ks_paused")
        .map(|v| bool_of(vm, v))
        .unwrap_or(true);
    Ok(if paused { Value::TRUE } else { Value::FALSE })
}
bool_attr_getter!(media_muted_get, "muted");
bool_attr_setter!(media_muted_set, "muted");
pub(super) fn media_current_time_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let t = get_internal(vm, host, this, "__ks_current_time")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0);
    Ok(Value::from_number(t))
}
pub(super) fn media_current_time_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let t = arg_f64(vm, host, args, 0).max(0.0);
    set_internal(vm, host, this, "__ks_current_time", Value::from_number(t));
    Ok(Value::UNDEFINED)
}
pub(super) fn media_duration_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let d = get_internal(vm, host, this, "__ks_duration")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(f64::NAN);
    Ok(Value::from_number(d))
}
pub(super) fn media_volume_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let v = get_internal(vm, host, this, "__ks_volume")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(1.0);
    Ok(Value::from_number(v))
}
pub(super) fn media_volume_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let v = arg_f64(vm, host, args, 0).clamp(0.0, 1.0);
    set_internal(vm, host, this, "__ks_volume", Value::from_number(v));
    Ok(Value::UNDEFINED)
}
pub(super) fn media_ready_state_get(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_i32(0))
}
pub(super) fn media_play(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    set_internal(vm, host, this, "__ks_paused", Value::FALSE);
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        dispatch_simple_event(vm, host, node, "play", false, false);
        dispatch_simple_event(vm, host, node, "playing", false, false);
    }
    Ok(resolved_promise(vm, host, Value::UNDEFINED))
}
pub(super) fn media_pause(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    set_internal(vm, host, this, "__ks_paused", Value::TRUE);
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        dispatch_simple_event(vm, host, node, "pause", false, false);
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn media_load(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        dispatch_simple_event(vm, host, node, "loadstart", false, false);
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn media_can_play_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ty = arg_str(vm, host, args, 0);
    let result = if ty.trim().is_empty() || !ty.contains('/') {
        ""
    } else {
        "maybe"
    };
    Ok(str_value(vm, result))
}

bool_attr_getter!(dialog_open_get, "open");
bool_attr_setter!(dialog_open_set, "open");
pub(super) fn dialog_show(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    set_attr_raw(vm, node, "open", "");
    Ok(Value::UNDEFINED)
}
pub(super) fn dialog_show_modal(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    set_attr_raw(vm, node, "open", "");
    set_internal(vm, host, this, "__ks_modal", Value::TRUE);
    Ok(Value::UNDEFINED)
}
pub(super) fn dialog_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    remove_attr_raw(vm, node, "open");
    set_internal(vm, host, this, "__ks_modal", Value::FALSE);
    dispatch_simple_event(vm, host, node, "close", false, false);
    Ok(Value::UNDEFINED)
}

bool_attr_getter!(details_open_get, "open");
bool_attr_setter!(details_open_set, "open");
