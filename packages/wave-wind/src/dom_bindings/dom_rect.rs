// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOMRect, DOMPoint and DOMQuad prototypes, constructors and helpers.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;
use crate::state::{
    install_accessor, install_ctor, install_data, install_method, make_dom_rect, make_proto,
};

use super::helpers::{
    arg, arg_f64, declare_hidden_proto, f64_of, get_internal, get_prop, global_value, hidden_proto,
    install_to_string_tag, make_plain_object, make_plain_object_with_proto, set_internal,
    set_reflector_proto,
};
use super::install::DomProtos;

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

fn dom_rect_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    name: &str,
) -> Result<Value, JsError> {
    let value = arg_f64(vm, host, args, 0);
    if let Some(id) = this.as_object() {
        install_data(
            vm,
            host,
            id,
            name,
            Value::from_number(value),
            true,
            true,
            true,
        );
    }
    Ok(Value::UNDEFINED)
}

fn dom_rect_set_x(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    dom_rect_set(vm, host, this, args, "x")
}
fn dom_rect_set_y(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    dom_rect_set(vm, host, this, args, "y")
}
fn dom_rect_set_width(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    dom_rect_set(vm, host, this, args, "width")
}
fn dom_rect_set_height(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    dom_rect_set(vm, host, this, args, "height")
}

/// WebIDL dictionary number member with its default when missing or undefined.
pub(super) fn dict_f64(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
    default: f64,
) -> f64 {
    if obj.is_nullish() {
        return default;
    }
    match get_prop(vm, host, obj, name) {
        Ok(v) if !v.is_undefined() => f64_of(vm, host, v),
        _ => default,
    }
}

pub(super) fn point_init(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> [f64; 4] {
    [
        dict_f64(vm, host, value, "x", 0.0),
        dict_f64(vm, host, value, "y", 0.0),
        dict_f64(vm, host, value, "z", 0.0),
        dict_f64(vm, host, value, "w", 1.0),
    ]
}

fn opt_num_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
    default: f64,
) -> f64 {
    match args.get(index) {
        Some(v) if !v.is_undefined() => f64_of(vm, host, *v),
        _ => default,
    }
}

fn rect_ctor_coords(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> [f64; 4] {
    [
        opt_num_arg(vm, host, args, 0, 0.0),
        opt_num_arg(vm, host, args, 1, 0.0),
        opt_num_arg(vm, host, args, 2, 0.0),
        opt_num_arg(vm, host, args, 3, 0.0),
    ]
}

fn rect_init_coords(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> [f64; 4] {
    [
        dict_f64(vm, host, value, "x", 0.0),
        dict_f64(vm, host, value, "y", 0.0),
        dict_f64(vm, host, value, "width", 0.0),
        dict_f64(vm, host, value, "height", 0.0),
    ]
}

fn make_dom_rect_read_only(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Value {
    let proto = hidden_proto(vm, "__ks_dom_rect_read_only_proto");
    let obj = make_plain_object_with_proto(vm, host, proto, &[]);
    if let Some(id) = obj.as_object() {
        install_data(vm, host, id, "x", Value::from_number(x), false, true, true);
        install_data(vm, host, id, "y", Value::from_number(y), false, true, true);
        install_data(
            vm,
            host,
            id,
            "width",
            Value::from_number(width),
            false,
            true,
            true,
        );
        install_data(
            vm,
            host,
            id,
            "height",
            Value::from_number(height),
            false,
            true,
            true,
        );
    }
    obj
}

fn make_point_with_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    coords: [f64; 4],
    proto: Option<ObjectId>,
) -> Value {
    let obj = make_plain_object_with_proto(vm, host, proto, &[]);
    for (i, name) in ["__ks_x", "__ks_y", "__ks_z", "__ks_w"].iter().enumerate() {
        set_internal(vm, host, obj, name, Value::from_number(coords[i]));
    }
    obj
}

pub(super) fn make_dom_point(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, coords: [f64; 4]) -> Value {
    let proto = hidden_proto(vm, "__ks_dom_point_proto");
    make_point_with_proto(vm, host, coords, proto)
}

fn make_dom_point_read_only(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, coords: [f64; 4]) -> Value {
    let proto = hidden_proto(vm, "__ks_dom_point_read_only_proto");
    make_point_with_proto(vm, host, coords, proto)
}

pub(super) fn make_dom_quad(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    pts: [[f64; 4]; 4],
) -> Value {
    let proto = hidden_proto(vm, "__ks_dom_quad_proto");
    let obj = make_plain_object_with_proto(vm, host, proto, &[]);
    let names = ["__ks_p1", "__ks_p2", "__ks_p3", "__ks_p4"];
    for (i, name) in names.iter().enumerate() {
        let point = make_dom_point(vm, host, pts[i]);
        set_internal(vm, host, obj, name, point);
    }
    obj
}

fn quad_from_rect_coords(x: f64, y: f64, width: f64, height: f64) -> [[f64; 4]; 4] {
    [
        [x, y, 0.0, 1.0],
        [x + width, y, 0.0, 1.0],
        [x + width, y + height, 0.0, 1.0],
        [x, y + height, 0.0, 1.0],
    ]
}

fn internal_f64(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    name: &str,
    default: f64,
) -> f64 {
    get_internal(vm, host, this, name)
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(default)
}

fn dom_point_x(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(internal_f64(
        vm, host, this, "__ks_x", 0.0,
    )))
}
fn dom_point_y(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(internal_f64(
        vm, host, this, "__ks_y", 0.0,
    )))
}
fn dom_point_z(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(internal_f64(
        vm, host, this, "__ks_z", 0.0,
    )))
}
fn dom_point_w(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(internal_f64(
        vm, host, this, "__ks_w", 1.0,
    )))
}

fn dom_point_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    name: &str,
) -> Result<Value, JsError> {
    let value = arg_f64(vm, host, args, 0);
    set_internal(vm, host, this, name, Value::from_number(value));
    Ok(Value::UNDEFINED)
}

fn dom_point_x_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    dom_point_set(vm, host, this, args, "__ks_x")
}
fn dom_point_y_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    dom_point_set(vm, host, this, args, "__ks_y")
}
fn dom_point_z_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    dom_point_set(vm, host, this, args, "__ks_z")
}
fn dom_point_w_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    dom_point_set(vm, host, this, args, "__ks_w")
}

fn point_ctor_coords(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> [f64; 4] {
    [
        opt_num_arg(vm, host, args, 0, 0.0),
        opt_num_arg(vm, host, args, 1, 0.0),
        opt_num_arg(vm, host, args, 2, 0.0),
        opt_num_arg(vm, host, args, 3, 1.0),
    ]
}

fn dom_point_read_only_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let coords = point_ctor_coords(vm, host, args);
    Ok(make_dom_point_read_only(vm, host, coords))
}

fn dom_point_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let coords = point_ctor_coords(vm, host, args);
    Ok(make_dom_point(vm, host, coords))
}

fn dom_point_read_only_from_point(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let coords = point_init(vm, host, arg(args, 0));
    Ok(make_dom_point_read_only(vm, host, coords))
}

fn dom_point_from_point(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let coords = point_init(vm, host, arg(args, 0));
    Ok(make_dom_point(vm, host, coords))
}

fn dom_point_to_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let p = point_init(vm, host, this);
    Ok(make_plain_object(
        vm,
        host,
        &[
            ("x", Value::from_number(p[0])),
            ("y", Value::from_number(p[1])),
            ("z", Value::from_number(p[2])),
            ("w", Value::from_number(p[3])),
        ],
    ))
}

fn quad_points(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> [[f64; 4]; 4] {
    let names = ["p1", "p2", "p3", "p4"];
    let mut pts = [[0.0, 0.0, 0.0, 1.0]; 4];
    for (i, name) in names.iter().enumerate() {
        let point = if value.is_nullish() {
            Value::UNDEFINED
        } else {
            get_prop(vm, host, value, name).unwrap_or(Value::UNDEFINED)
        };
        pts[i] = point_init(vm, host, point);
    }
    pts
}

fn quad_point_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    name: &str,
) -> Result<Value, JsError> {
    Ok(get_internal(vm, host, this, name).unwrap_or(Value::UNDEFINED))
}

fn dom_quad_p1(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    quad_point_get(vm, host, this, "__ks_p1")
}
fn dom_quad_p2(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    quad_point_get(vm, host, this, "__ks_p2")
}
fn dom_quad_p3(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    quad_point_get(vm, host, this, "__ks_p3")
}
fn dom_quad_p4(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    quad_point_get(vm, host, this, "__ks_p4")
}

fn dom_quad_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut pts = [[0.0, 0.0, 0.0, 1.0]; 4];
    for (i, slot) in pts.iter_mut().enumerate() {
        *slot = point_init(vm, host, arg(args, i));
    }
    Ok(make_dom_quad(vm, host, pts))
}

fn dom_quad_from_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let [x, y, w, h] = rect_init_coords(vm, host, arg(args, 0));
    Ok(make_dom_quad(vm, host, quad_from_rect_coords(x, y, w, h)))
}

fn dom_quad_from_quad(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let pts = quad_points(vm, host, arg(args, 0));
    Ok(make_dom_quad(vm, host, pts))
}

fn dom_quad_get_bounds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let pts = quad_points(vm, host, this);
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in pts {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    Ok(make_dom_rect(
        vm,
        host,
        min_x,
        min_y,
        max_x - min_x,
        max_y - min_y,
    ))
}

fn dom_quad_to_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let pts = quad_points(vm, host, this);
    let names = ["p1", "p2", "p3", "p4"];
    let mut entries = Vec::with_capacity(4);
    for (i, &name) in names.iter().enumerate() {
        let p = pts[i];
        let inner = make_plain_object(
            vm,
            host,
            &[
                ("x", Value::from_number(p[0])),
                ("y", Value::from_number(p[1])),
                ("z", Value::from_number(p[2])),
                ("w", Value::from_number(p[3])),
            ],
        );
        entries.push((name, inner));
    }
    Ok(make_plain_object(vm, host, &entries))
}

pub(super) fn dom_rect_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let [x, y, w, h] = rect_ctor_coords(vm, host, args);
    Ok(make_dom_rect(vm, host, x, y, w, h))
}

fn dom_rect_read_only_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let [x, y, w, h] = rect_ctor_coords(vm, host, args);
    Ok(make_dom_rect_read_only(vm, host, x, y, w, h))
}

fn dom_rect_from_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let [x, y, w, h] = rect_init_coords(vm, host, arg(args, 0));
    Ok(make_dom_rect(vm, host, x, y, w, h))
}

fn dom_rect_read_only_from_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let [x, y, w, h] = rect_init_coords(vm, host, arg(args, 0));
    Ok(make_dom_rect_read_only(vm, host, x, y, w, h))
}

fn install_dom_rect_extras(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, protos: &DomProtos) {
    let ro = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_dom_rect_read_only_proto", ro);
    set_reflector_proto(vm, Value::from_object(protos.dom_rect), Some(ro));
    install_to_string_tag(vm, host, ro, "DOMRectReadOnly");
    install_accessor(vm, host, ro, "x", Some(dom_rect_x), None);
    install_accessor(vm, host, ro, "y", Some(dom_rect_y), None);
    install_accessor(vm, host, ro, "width", Some(dom_rect_width), None);
    install_accessor(vm, host, ro, "height", Some(dom_rect_height), None);
    install_accessor(vm, host, ro, "top", Some(dom_rect_top), None);
    install_accessor(vm, host, ro, "right", Some(dom_rect_right), None);
    install_accessor(vm, host, ro, "bottom", Some(dom_rect_bottom), None);
    install_accessor(vm, host, ro, "left", Some(dom_rect_left), None);
    install_method(vm, host, ro, "toJSON", dom_rect_to_json);
    let ro_ctor = install_ctor(vm, host, "DOMRectReadOnly", ro, dom_rect_read_only_ctor);
    install_method(vm, host, ro_ctor, "fromRect", dom_rect_read_only_from_rect);
    install_accessor(
        vm,
        host,
        protos.dom_rect,
        "x",
        Some(dom_rect_x),
        Some(dom_rect_set_x),
    );
    install_accessor(
        vm,
        host,
        protos.dom_rect,
        "y",
        Some(dom_rect_y),
        Some(dom_rect_set_y),
    );
    install_accessor(
        vm,
        host,
        protos.dom_rect,
        "width",
        Some(dom_rect_width),
        Some(dom_rect_set_width),
    );
    install_accessor(
        vm,
        host,
        protos.dom_rect,
        "height",
        Some(dom_rect_height),
        Some(dom_rect_set_height),
    );
    if let Some(ctor) = global_value(vm, host, "DOMRect").as_object() {
        install_method(vm, host, ctor, "fromRect", dom_rect_from_rect);
    }
}

fn install_dom_point_protos(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let ro = make_proto(vm, None);
    let point = make_proto(vm, Some(ro));
    declare_hidden_proto(vm, "__ks_dom_point_read_only_proto", ro);
    declare_hidden_proto(vm, "__ks_dom_point_proto", point);
    install_to_string_tag(vm, host, ro, "DOMPointReadOnly");
    install_to_string_tag(vm, host, point, "DOMPoint");
    install_accessor(vm, host, ro, "x", Some(dom_point_x), None);
    install_accessor(vm, host, ro, "y", Some(dom_point_y), None);
    install_accessor(vm, host, ro, "z", Some(dom_point_z), None);
    install_accessor(vm, host, ro, "w", Some(dom_point_w), None);
    install_method(vm, host, ro, "toJSON", dom_point_to_json);
    let ro_ctor = install_ctor(vm, host, "DOMPointReadOnly", ro, dom_point_read_only_ctor);
    install_method(
        vm,
        host,
        ro_ctor,
        "fromPoint",
        dom_point_read_only_from_point,
    );
    install_accessor(
        vm,
        host,
        point,
        "x",
        Some(dom_point_x),
        Some(dom_point_x_set),
    );
    install_accessor(
        vm,
        host,
        point,
        "y",
        Some(dom_point_y),
        Some(dom_point_y_set),
    );
    install_accessor(
        vm,
        host,
        point,
        "z",
        Some(dom_point_z),
        Some(dom_point_z_set),
    );
    install_accessor(
        vm,
        host,
        point,
        "w",
        Some(dom_point_w),
        Some(dom_point_w_set),
    );
    let ctor = install_ctor(vm, host, "DOMPoint", point, dom_point_ctor);
    install_method(vm, host, ctor, "fromPoint", dom_point_from_point);
}

fn install_dom_quad_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let quad = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_dom_quad_proto", quad);
    install_to_string_tag(vm, host, quad, "DOMQuad");
    install_accessor(vm, host, quad, "p1", Some(dom_quad_p1), None);
    install_accessor(vm, host, quad, "p2", Some(dom_quad_p2), None);
    install_accessor(vm, host, quad, "p3", Some(dom_quad_p3), None);
    install_accessor(vm, host, quad, "p4", Some(dom_quad_p4), None);
    install_method(vm, host, quad, "getBounds", dom_quad_get_bounds);
    install_method(vm, host, quad, "toJSON", dom_quad_to_json);
    let ctor = install_ctor(vm, host, "DOMQuad", quad, dom_quad_ctor);
    install_method(vm, host, ctor, "fromRect", dom_quad_from_rect);
    install_method(vm, host, ctor, "fromQuad", dom_quad_from_quad);
}

pub(super) fn install_geometry_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    install_dom_rect_extras(vm, host, protos);
    install_dom_point_protos(vm, host);
    install_dom_quad_proto(vm, host);
}
