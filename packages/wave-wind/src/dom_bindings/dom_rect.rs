// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOMRect prototype getters and constructor.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::make_dom_rect;

use super::helpers::{arg_f64, f64_of, get_prop, make_plain_object};

pub(super) fn dom_rect_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    name: &str,
) -> f64 {
    get_prop(vm, host, this, name)
        .ok()
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0)
}

pub(super) fn dom_rect_x(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "x")))
}
pub(super) fn dom_rect_y(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "y")))
}
pub(super) fn dom_rect_width(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "width")))
}
pub(super) fn dom_rect_height(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "height")))
}
pub(super) fn dom_rect_top(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "y")))
}
pub(super) fn dom_rect_left(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(dom_rect_get(vm, host, this, "x")))
}
pub(super) fn dom_rect_right(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let x = dom_rect_get(vm, host, this, "x");
    let w = dom_rect_get(vm, host, this, "width");
    Ok(Value::from_number(x + w))
}
pub(super) fn dom_rect_bottom(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let y = dom_rect_get(vm, host, this, "y");
    let h = dom_rect_get(vm, host, this, "height");
    Ok(Value::from_number(y + h))
}

pub(super) fn dom_rect_to_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let x = dom_rect_get(vm, host, this, "x");
    let y = dom_rect_get(vm, host, this, "y");
    let w = dom_rect_get(vm, host, this, "width");
    let h = dom_rect_get(vm, host, this, "height");
    Ok(make_plain_object(
        vm,
        host,
        &[
            ("x", Value::from_number(x)),
            ("y", Value::from_number(y)),
            ("width", Value::from_number(w)),
            ("height", Value::from_number(h)),
            ("top", Value::from_number(y)),
            ("left", Value::from_number(x)),
            ("right", Value::from_number(x + w)),
            ("bottom", Value::from_number(y + h)),
        ],
    ))
}

pub(super) fn dom_rect_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = if args.first().is_some_and(|v| !v.is_undefined()) {
        arg_f64(vm, host, args, 0)
    } else {
        0.0
    };
    let y = if args.get(1).is_some_and(|v| !v.is_undefined()) {
        arg_f64(vm, host, args, 1)
    } else {
        0.0
    };
    let w = if args.get(2).is_some_and(|v| !v.is_undefined()) {
        arg_f64(vm, host, args, 2)
    } else {
        0.0
    };
    let h = if args.get(3).is_some_and(|v| !v.is_undefined()) {
        arg_f64(vm, host, args, 3)
    } else {
        0.0
    };
    Ok(make_dom_rect(vm, host, x, y, w, h))
}
