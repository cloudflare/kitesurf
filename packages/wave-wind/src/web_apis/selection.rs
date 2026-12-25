// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Selection` implementation and prototype installer.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, set_element};

use crate::state::{make_js_array, make_proto, type_error, with_state, with_state_mut};
use crate::wind_interface;

use super::helpers::{
    arg, array_len, bool_val, define_hidden, get_hidden, get_hidden_usize, illegal_constructor,
    install_symbol_data, new_object_with_proto, proto_of_global, set_hidden, str_value, this_obj,
    value_to_number,
};
use super::range::{
    create_range_impl, get_hidden_range_node, range_arg_offset, range_bounds, range_compare_points,
    range_node_length, range_node_value, range_nodes_same_root, set_hidden_range_node,
    unwrap_range_node,
};
use super::range_ops::range_collapse;
use super::range_clone::range_text_value;

// Selection

pub(super) fn selection_ranges_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Value, JsError> {
    let value = get_hidden(vm, host, obj, "__ks_ranges")?;
    if value.is_object() {
        return Ok(value);
    }
    let array = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_ranges", array)?;
    Ok(array)
}

pub(super) fn selection_set_ranges(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    ranges: Vec<Value>,
) -> Result<(), JsError> {
    let array = make_js_array(vm, host, &ranges, None);
    set_hidden(vm, host, obj, "__ks_ranges", array)
}

pub fn get_selection(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    if let Some(id) = with_state(|s| s.selection_obj) {
        return Value::from_object(id);
    }
    let proto = match with_state(|s| s.protos.selection) {
        Some(p) => Some(p),
        None => match proto_of_global(vm, host, "Selection") {
            Ok(p) => {
                with_state_mut(|s| s.protos.selection = p);
                p
            }
            Err(_) => None,
        },
    };
    let obj = new_object_with_proto(vm, proto);
    let ranges = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_ranges", ranges);
    with_state_mut(|s| s.selection_obj = Some(obj));
    Value::from_object(obj)
}

pub(super) fn selection_range_count_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    Ok(Value::from_u32(array_len(vm, host, ranges) as u32))
}

pub(super) fn selection_add_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let range = arg(args, 0);
    let ranges = selection_ranges_array(vm, host, obj)?;
    let len = array_len(vm, host, ranges);
    set_element(vm, host, ranges, Value::from_i32(len as i32), range, false)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_remove_all_ranges(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    selection_set_ranges(vm, host, obj, Vec::new())?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_get_range_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let index = value_to_number(vm, host, arg(args, 0))
        .unwrap_or(0.0)
        .max(0.0) as i32;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if index >= array_len(vm, host, ranges) as i32 {
        return Err(type_error("IndexSizeError"));
    }
    get_element(vm, host, ranges, Value::from_i32(index))
}

pub(super) fn selection_collapse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node_val = arg(args, 0);
    if node_val.is_null() {
        return selection_set_ranges(vm, host, obj, Vec::new()).map(|_| Value::UNDEFINED);
    }
    let node = unwrap_range_node(vm, host, node_val)?;
    let offset = range_arg_offset(vm, host, args, 1) as u32;
    let range = create_range_impl(vm, host)?;
    set_hidden_range_node(vm, host, range, "__ks_start_container", node)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_start_offset",
        Value::from_u32(offset),
    )?;
    set_hidden_range_node(vm, host, range, "__ks_end_container", node)?;
    set_hidden(vm, host, range, "__ks_end_offset", Value::from_u32(offset))?;
    selection_set_ranges(vm, host, obj, vec![Value::from_object(range)])?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_collapse_to_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::UNDEFINED);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let (sc, so, _, _) = range_bounds(vm, host, range_id)?;
    set_hidden_range_node(vm, host, range_id, "__ks_end_container", sc)?;
    set_hidden(
        vm,
        host,
        range_id,
        "__ks_end_offset",
        Value::from_u32(so as u32),
    )?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_collapse_to_end(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::UNDEFINED);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let (_, _, ec, eo) = range_bounds(vm, host, range_id)?;
    set_hidden_range_node(vm, host, range_id, "__ks_start_container", ec)?;
    set_hidden(
        vm,
        host,
        range_id,
        "__ks_start_offset",
        Value::from_u32(eo as u32),
    )?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_extend(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let offset = range_arg_offset(vm, host, args, 1) as u32;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        let range = create_range_impl(vm, host)?;
        set_hidden_range_node(vm, host, range, "__ks_start_container", node)?;
        set_hidden(
            vm,
            host,
            range,
            "__ks_start_offset",
            Value::from_u32(offset),
        )?;
        set_hidden_range_node(vm, host, range, "__ks_end_container", node)?;
        set_hidden(vm, host, range, "__ks_end_offset", Value::from_u32(offset))?;
        selection_set_ranges(vm, host, obj, vec![Value::from_object(range)])?;
        return Ok(Value::UNDEFINED);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    if let Some(range_id) = range.as_object() {
        set_hidden_range_node(vm, host, range_id, "__ks_end_container", node)?;
        set_hidden(
            vm,
            host,
            range_id,
            "__ks_end_offset",
            Value::from_u32(offset),
        )?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(str_value(vm, ""));
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(str_value(vm, ""));
    };
    let text = range_text_value(vm, host, range_id)?;
    Ok(str_value(vm, &text))
}

pub(super) fn selection_contains_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::FALSE);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::FALSE);
    };
    let (sc, so, ec, eo) = range_bounds(vm, host, range_id)?;
    if !range_nodes_same_root(vm, host, sc, node) {
        return Ok(Value::FALSE);
    }
    let len = range_node_length(vm, host, node)?;
    let inside = range_compare_points(vm, host, sc, so, node, 0) <= 0
        && range_compare_points(vm, host, node, len, ec, eo) <= 0;
    Ok(bool_val(inside))
}

pub(super) fn selection_select_all_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let end = range_node_length(vm, host, node)?;
    let range = create_range_impl(vm, host)?;
    set_hidden_range_node(vm, host, range, "__ks_start_container", node)?;
    set_hidden(vm, host, range, "__ks_start_offset", Value::from_i32(0))?;
    set_hidden_range_node(vm, host, range, "__ks_end_container", node)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_end_offset",
        Value::from_u32(end as u32),
    )?;
    selection_set_ranges(vm, host, obj, vec![Value::from_object(range)])?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_delete_from_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) > 0 {
        let range = get_element(vm, host, ranges, Value::from_i32(0))?;
        if let Some(range_id) = range.as_object() {
            range_collapse(vm, host, Value::from_object(range_id), &[Value::TRUE])?;
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_is_collapsed_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::TRUE);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::TRUE);
    };
    let (sc, so, ec, eo) = range_bounds(vm, host, range_id)?;
    Ok(bool_val(sc == ec && so == eo))
}

pub(super) fn selection_type_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(str_value(vm, "None"));
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(str_value(vm, "None"));
    };
    let (sc, so, ec, eo) = range_bounds(vm, host, range_id)?;
    if sc == ec && so == eo {
        Ok(str_value(vm, "Caret"))
    } else {
        Ok(str_value(vm, "Range"))
    }
}

pub(super) fn selection_anchor_node_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::NULL);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::NULL);
    };
    let node = get_hidden_range_node(vm, host, range_id, "__ks_start_container")?;
    Ok(range_node_value(vm, node))
}

pub(super) fn selection_anchor_offset_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::from_i32(0));
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::from_i32(0));
    };
    Ok(Value::from_u32(
        get_hidden_usize(vm, host, range_id, "__ks_start_offset")? as u32,
    ))
}

pub(super) fn selection_focus_node_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::NULL);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::NULL);
    };
    let node = get_hidden_range_node(vm, host, range_id, "__ks_end_container")?;
    Ok(range_node_value(vm, node))
}

pub(super) fn selection_focus_offset_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(Value::from_i32(0));
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    let Some(range_id) = range.as_object() else {
        return Ok(Value::from_i32(0));
    };
    Ok(Value::from_u32(
        get_hidden_usize(vm, host, range_id, "__ks_end_offset")? as u32,
    ))
}

pub(super) fn selection_set_base_and_extent(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let anchor = unwrap_range_node(vm, host, arg(args, 0))?;
    let anchor_offset = range_arg_offset(vm, host, args, 1) as u32;
    let focus = unwrap_range_node(vm, host, arg(args, 2))?;
    let focus_offset = range_arg_offset(vm, host, args, 3) as u32;
    let (focus, focus_offset) = if range_nodes_same_root(vm, host, anchor, focus) {
        (focus, focus_offset)
    } else {
        (anchor, anchor_offset)
    };
    let range = create_range_impl(vm, host)?;
    set_hidden_range_node(vm, host, range, "__ks_start_container", anchor)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_start_offset",
        Value::from_u32(anchor_offset),
    )?;
    set_hidden_range_node(vm, host, range, "__ks_end_container", focus)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_end_offset",
        Value::from_u32(focus_offset),
    )?;
    selection_set_ranges(vm, host, obj, vec![Value::from_object(range)])?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_modify(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

wind_interface! {
    fn install_selection_ctor(vm, host, proto) {
        ctor "Selection" => illegal_constructor;
    }
}

wind_interface! {
    fn install_selection_proto(vm, host, proto) {
        readonly "rangeCount" => selection_range_count_getter;
        method "addRange" => selection_add_range;
        method "removeAllRanges" => selection_remove_all_ranges;
        method "getRangeAt" => selection_get_range_at;
        method "collapse" => selection_collapse;
        method "collapseToStart" => selection_collapse_to_start;
        method "collapseToEnd" => selection_collapse_to_end;
        method "extend" => selection_extend;
        method "toString" => selection_to_string;
        method "containsNode" => selection_contains_node;
        method "selectAllChildren" => selection_select_all_children;
        method "deleteFromDocument" => selection_delete_from_document;
        readonly "isCollapsed" => selection_is_collapsed_getter;
        readonly "type" => selection_type_getter;
        readonly "anchorNode" => selection_anchor_node_getter;
        readonly "anchorOffset" => selection_anchor_offset_getter;
        readonly "focusNode" => selection_focus_node_getter;
        readonly "focusOffset" => selection_focus_offset_getter;
        method "setBaseAndExtent" => selection_set_base_and_extent;
        method "modify" => selection_modify;
    }
}

pub(super) fn install_selection(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.selection = Some(proto));
    install_selection_ctor(vm, host, proto);
    let tag = str_value(vm, "Selection");
    install_symbol_data(vm, host, proto, "toStringTag", tag);
    install_selection_proto(vm, host, proto);
}
