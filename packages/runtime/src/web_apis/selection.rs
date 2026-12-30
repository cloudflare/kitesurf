// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Selection` implementation and prototype installer.

use std::collections::HashMap;

use markup5ever::LocalName;
use style::properties::{PropertyDeclarationId, PropertyId};
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, is_callable};

use crate::events::TargetKey;
use crate::state::{
    WaveWindState, install_accessor, make_js_array, make_proto, type_error, with_state,
    with_state_mut,
};
use crate::traits::{WaveCharacterData, WaveDocument, WaveElement, WaveNode, WavePage};
use crate::wind_interface;

use super::dom_exception::throw_dom_exception;
use super::event_init::create_event_obj;
use super::helpers::{
    arg, array_len, bool_val, define_hidden, get_hidden, illegal_constructor, install_symbol_data,
    new_object_with_proto, proto_of_global, set_hidden, str_value, this_obj, to_bool,
    value_to_number,
};
use super::range::{
    RangeNode, create_range_impl, is_shadow_root_node, light_parent_node, range_arg_offset,
    range_bounds, range_common_ancestor_light, range_compare_points, range_node_length,
    range_node_type, range_node_value, range_nodes_same_root, set_hidden_range_node,
    unwrap_range_node, webidl_unsigned_long,
};
use super::range_ops::range_collapse;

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

fn selection_is_range(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    get_hidden(vm, host, obj, "__ks_start_container")
        .map(|v| !v.is_undefined())
        .unwrap_or(false)
}

fn selection_backward(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> bool {
    get_hidden(vm, host, obj, "__ks_backward")
        .map(|v| to_bool(vm, v))
        .unwrap_or(false)
}

fn selection_schedule_change(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    let scheduled = get_hidden(vm, host, obj, "__ks_changeScheduled")
        .map(|v| to_bool(vm, v))
        .unwrap_or(false);
    if scheduled {
        return;
    }
    let _ = set_hidden(vm, host, obj, "__ks_changeScheduled", Value::TRUE);
    let atom = vm.intern("selectionchangeFire");
    let callback = vm.register_native(atom, selectionchange_fire);
    let _ = super::timers::timer_schedule(vm, 0.0, None, callback, Vec::new(), false);
}

fn selectionchange_fire(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(sel) = with_state(|s| s.selection_obj) {
        let _ = set_hidden(vm, host, sel, "__ks_changeScheduled", Value::FALSE);
    }
    let root = with_state(|s| s.page.document_root());
    let target = with_state_mut(|s| s.wrap_node(vm, root));
    let event = create_event_obj(vm, host, "Event", "selectionchange", false, false);
    let _ = crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(root), target, event);
    Ok(Value::UNDEFINED)
}

fn selection_apply_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    range: Value,
    backward: bool,
) -> Result<(), JsError> {
    selection_set_ranges(vm, host, obj, vec![range])?;
    let _ = set_hidden(vm, host, obj, "__ks_backward", bool_val(backward));
    selection_schedule_change(vm, host, obj);
    Ok(())
}

fn selection_clear_ranges(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<(), JsError> {
    selection_set_ranges(vm, host, obj, Vec::new())?;
    let _ = set_hidden(vm, host, obj, "__ks_backward", Value::FALSE);
    selection_schedule_change(vm, host, obj);
    Ok(())
}

fn selection_first_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Option<ObjectId>, JsError> {
    let ranges = selection_ranges_array(vm, host, obj)?;
    if array_len(vm, host, ranges) == 0 {
        return Ok(None);
    }
    let range = get_element(vm, host, ranges, Value::from_i32(0))?;
    Ok(range.as_object())
}

type SelectionBounds = (RangeNode, usize, RangeNode, usize, bool);

fn selection_first_bounds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Option<SelectionBounds>, JsError> {
    let Some(range) = selection_first_range(vm, host, obj)? else {
        return Ok(None);
    };
    let (sc, so, ec, eo) = range_bounds(vm, host, range)?;
    let backward = selection_backward(vm, host, obj);
    Ok(Some((sc, so, ec, eo, backward)))
}

fn range_node_in_document(node: RangeNode) -> bool {
    let RangeNode::Node(start) = node else {
        return false;
    };
    with_state(|s| {
        let page = &s.page;
        let doc_root = page.document_root();
        let mut cur = start;
        loop {
            if cur == doc_root {
                return true;
            }
            if let Some(parent) = light_parent_node(page, cur) {
                cur = parent;
                continue;
            }
            if is_shadow_root_node(page, cur)
                && let Some(host) = page.doc.shadow_root_data(cur).map(|d| d.host)
            {
                cur = host;
                continue;
            }
            return false;
        }
    })
}

fn range_child_count(node: RangeNode) -> usize {
    match node {
        RangeNode::Node(n) => with_state(|s| s.page.child_nodes(n).len()),
        RangeNode::Attr(_) => 0,
    }
}

fn selection_apply_collapsed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    node: RangeNode,
    offset: usize,
) -> Result<(), JsError> {
    let range = create_range_impl(vm, host)?;
    set_hidden_range_node(vm, host, range, "__ks_start_container", node)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_start_offset",
        Value::from_u32(offset as u32),
    )?;
    set_hidden_range_node(vm, host, range, "__ks_end_container", node)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_end_offset",
        Value::from_u32(offset as u32),
    )?;
    selection_apply_range(vm, host, obj, Value::from_object(range), false)
}

fn selection_apply_anchor_focus(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    anchor: RangeNode,
    anchor_offset: usize,
    focus: RangeNode,
    focus_offset: usize,
) -> Result<(), JsError> {
    let comparison = range_compare_points(vm, host, anchor, anchor_offset, focus, focus_offset);
    let backward = comparison > 0;
    let (start, start_offset, end, end_offset) = if backward {
        (focus, focus_offset, anchor, anchor_offset)
    } else {
        (anchor, anchor_offset, focus, focus_offset)
    };
    let range = create_range_impl(vm, host)?;
    set_hidden_range_node(vm, host, range, "__ks_start_container", start)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_start_offset",
        Value::from_u32(start_offset as u32),
    )?;
    set_hidden_range_node(vm, host, range, "__ks_end_container", end)?;
    set_hidden(
        vm,
        host,
        range,
        "__ks_end_offset",
        Value::from_u32(end_offset as u32),
    )?;
    selection_apply_range(vm, host, obj, Value::from_object(range), backward)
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
    define_hidden(vm, host, obj, "__ks_backward", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_changeScheduled", Value::FALSE);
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
    if !selection_is_range(vm, host, range) {
        return Err(type_error(
            "Failed to execute 'addRange' on 'Selection': parameter is not of type Range.",
        ));
    }
    let Some(range_id) = range.as_object() else {
        return Err(type_error("Parameter is not of type Range."));
    };
    let (sc, _, _, _) = range_bounds(vm, host, range_id)?;
    if !range_node_in_document(sc) {
        return Ok(Value::UNDEFINED);
    }
    if selection_first_range(vm, host, obj)?.is_some() {
        return Ok(Value::UNDEFINED);
    }
    selection_apply_range(vm, host, obj, range, false)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_remove_all_ranges(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    selection_clear_ranges(vm, host, obj)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_remove_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let range = arg(args, 0);
    if !selection_is_range(vm, host, range) {
        return Err(type_error(
            "Failed to execute 'removeRange' on 'Selection': parameter is not of type Range.",
        ));
    }
    let range_id = range.as_object();
    let current = selection_first_range(vm, host, obj)?;
    if current.is_none() || current != range_id {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotFoundError",
            "The given Range is not in the selection.",
        ));
    }
    selection_clear_ranges(vm, host, obj)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_get_range_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let index = webidl_unsigned_long(value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0));
    let ranges = selection_ranges_array(vm, host, obj)?;
    if index != 0 || array_len(vm, host, ranges) == 0 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Selection.getRangeAt: index out of range.",
        ));
    }
    get_element(vm, host, ranges, Value::from_i32(0))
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
        return selection_clear_ranges(vm, host, obj).map(|_| Value::UNDEFINED);
    }
    let node = unwrap_range_node(vm, host, node_val)?;
    let offset = range_arg_offset(vm, host, args, 1);
    if range_node_type(vm, host, node) == 10 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "collapsed node cannot be a doctype.",
        ));
    }
    if offset > range_node_length(vm, host, node)? {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "collapse offset is out of bounds.",
        ));
    }
    if !range_node_in_document(node) {
        return Ok(Value::UNDEFINED);
    }
    selection_apply_collapsed(vm, host, obj, node, offset)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_set_position(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    selection_collapse(vm, host, this, args)
}

pub(super) fn selection_collapse_to_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some((sc, so, _, _, _)) = selection_first_bounds(vm, host, obj)? else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "Selection has no range.",
        ));
    };
    selection_apply_collapsed(vm, host, obj, sc, so)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_collapse_to_end(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some((_, _, ec, eo, _)) = selection_first_bounds(vm, host, obj)? else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "Selection has no range.",
        ));
    };
    selection_apply_collapsed(vm, host, obj, ec, eo)?;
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
    let offset = range_arg_offset(vm, host, args, 1);
    if !range_node_in_document(node) {
        return Ok(Value::UNDEFINED);
    }
    let Some((sc, so, ec, eo, backward)) = selection_first_bounds(vm, host, obj)? else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "Selection has no range.",
        ));
    };
    if range_node_type(vm, host, node) == 10 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "extend offset node cannot be a doctype.",
        ));
    }
    if offset > range_node_length(vm, host, node)? {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "extend offset is out of bounds.",
        ));
    }
    let (anchor, anchor_offset) = if backward { (ec, eo) } else { (sc, so) };
    if !range_nodes_same_root(vm, host, anchor, node) {
        return selection_apply_anchor_focus(vm, host, obj, node, offset, node, offset)
            .map(|_| Value::UNDEFINED);
    }
    selection_apply_anchor_focus(vm, host, obj, anchor, anchor_offset, node, offset)
        .map(|_| Value::UNDEFINED)
}

pub(super) fn selection_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some(range) = selection_first_range(vm, host, obj)? else {
        return Ok(str_value(vm, ""));
    };
    let (sc, so, ec, eo) = range_bounds(vm, host, range)?;
    let (RangeNode::Node(sn), RangeNode::Node(en)) = (sc, ec) else {
        return Ok(str_value(vm, ""));
    };
    if sn == en && so == eo {
        return Ok(str_value(vm, ""));
    }
    with_state_mut(|s| s.page.doc.resolve_styles());
    let text = with_state(|s| rendered_range_text(&s.page, sn, so, en, eo));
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
    let allow_partial = to_bool(vm, arg(args, 1));
    let Some((sc, so, ec, eo, _)) = selection_first_bounds(vm, host, obj)? else {
        return Ok(Value::FALSE);
    };
    if !range_node_in_document(node) || !range_nodes_same_root(vm, host, sc, node) {
        return Ok(Value::FALSE);
    }
    let len = range_node_length(vm, host, node)?;
    let inside = if allow_partial {
        range_compare_points(vm, host, node, 0, ec, eo) < 0
            && range_compare_points(vm, host, node, len, sc, so) > 0
    } else {
        range_compare_points(vm, host, sc, so, node, 0) <= 0
            && range_compare_points(vm, host, node, len, ec, eo) <= 0
    };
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
    if range_node_type(vm, host, node) == 10 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "selectAllChildren: doctype is not a valid boundary point node.",
        ));
    }
    if !range_node_in_document(node) {
        return Ok(Value::UNDEFINED);
    }
    let end = range_child_count(node);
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
    selection_apply_range(vm, host, obj, Value::from_object(range), false)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_delete_from_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    if let Some(range) = selection_first_range(vm, host, obj)? {
        range_collapse(vm, host, Value::from_object(range), &[Value::TRUE])?;
        let _ = set_hidden(vm, host, obj, "__ks_backward", Value::FALSE);
        selection_schedule_change(vm, host, obj);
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
    let Some((sc, so, ec, eo, _)) = selection_first_bounds(vm, host, obj)? else {
        return Ok(Value::TRUE);
    };
    Ok(bool_val(sc == ec && so == eo))
}

pub(super) fn selection_type_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some((sc, so, ec, eo, _)) = selection_first_bounds(vm, host, obj)? else {
        return Ok(str_value(vm, "None"));
    };
    if sc == ec && so == eo {
        Ok(str_value(vm, "Caret"))
    } else {
        Ok(str_value(vm, "Range"))
    }
}

pub(super) fn selection_direction_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some((_, _, _, _, backward)) = selection_first_bounds(vm, host, obj)? else {
        return Ok(str_value(vm, "none"));
    };
    if backward {
        Ok(str_value(vm, "backward"))
    } else {
        Ok(str_value(vm, "forward"))
    }
}

pub(super) fn selection_anchor_node_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some((sc, _, ec, _, backward)) = selection_first_bounds(vm, host, obj)? else {
        return Ok(Value::NULL);
    };
    Ok(range_node_value(vm, if backward { ec } else { sc }))
}

pub(super) fn selection_anchor_offset_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some((_, so, _, eo, backward)) = selection_first_bounds(vm, host, obj)? else {
        return Ok(Value::from_i32(0));
    };
    let offset = if backward { eo } else { so };
    Ok(Value::from_u32(offset as u32))
}

pub(super) fn selection_focus_node_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some((sc, _, ec, _, backward)) = selection_first_bounds(vm, host, obj)? else {
        return Ok(Value::NULL);
    };
    Ok(range_node_value(vm, if backward { sc } else { ec }))
}

pub(super) fn selection_focus_offset_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some((_, so, _, eo, backward)) = selection_first_bounds(vm, host, obj)? else {
        return Ok(Value::from_i32(0));
    };
    let offset = if backward { so } else { eo };
    Ok(Value::from_u32(offset as u32))
}

pub(super) fn selection_set_base_and_extent(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    if args.len() < 4 {
        return Err(type_error(
            "Failed to execute 'setBaseAndExtent' on 'Selection': 4 arguments required.",
        ));
    }
    let anchor = unwrap_range_node(vm, host, arg(args, 0))?;
    let anchor_offset = range_arg_offset(vm, host, args, 1);
    let focus = unwrap_range_node(vm, host, arg(args, 2))?;
    let focus_offset = range_arg_offset(vm, host, args, 3);
    let anchor_len = range_node_length(vm, host, anchor)?;
    let focus_len = range_node_length(vm, host, focus)?;
    if anchor_offset > anchor_len || focus_offset > focus_len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "setBaseAndExtent: offset is out of bounds.",
        ));
    }
    if !range_node_in_document(anchor) || !range_node_in_document(focus) {
        return Ok(Value::UNDEFINED);
    }
    selection_apply_anchor_focus(vm, host, obj, anchor, anchor_offset, focus, focus_offset)?;
    Ok(Value::UNDEFINED)
}

const SEL_WHITESPACE_COLLAPSE: u8 = 0;
const SEL_WHITESPACE_PRESERVE: u8 = 1;
const SEL_WHITESPACE_PRESERVE_BREAKS: u8 = 2;

#[derive(Clone, Copy)]
struct TextState {
    selectable: bool,
    visible: bool,
    mode: u8,
    transform: u8,
}

impl TextState {
    fn initial() -> Self {
        Self {
            selectable: true,
            visible: true,
            mode: SEL_WHITESPACE_COLLAPSE,
            transform: 0,
        }
    }
}

fn is_element(page: &WavePage, node: NodeId) -> bool {
    page.node_type(node) == 1
}

fn is_text(page: &WavePage, node: NodeId) -> bool {
    page.node_type(node) == 3
}

fn tag_lower(page: &WavePage, node: NodeId) -> String {
    page.local_name(node)
        .map(|name| name.to_string().to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_html_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\u{c}' | '\r')
}

fn is_space_unit(unit: u16) -> bool {
    matches!(unit, 0x20 | 0x09 | 0x0a | 0x0c | 0x0d)
}

fn units_to_string(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn node_text_units(page: &WavePage, node: NodeId) -> Vec<u16> {
    page.data(node)
        .map(|text| text.encode_utf16().collect())
        .unwrap_or_default()
}

fn computed_property(cv: &style::properties::ComputedValues, prop: &str) -> String {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return String::new();
    };
    match id.longhand_id() {
        Some(longhand) => cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)),
        None => match &id {
            PropertyId::Custom(name) => {
                cv.computed_value_to_string(PropertyDeclarationId::Custom(name))
            }
            _ => String::new(),
        },
    }
}

fn strip_important(value: &str) -> &str {
    let lower = value.to_ascii_lowercase();
    if lower.ends_with("!important") {
        return value[..value.len() - 10].trim();
    }
    value.trim()
}

fn inline_style_value(page: &WavePage, node: NodeId, prop: &str) -> Option<String> {
    let style_attr = LocalName::from("style");
    let (_, raw) = page.get_attribute(node, &style_attr)?;
    for declaration in raw.split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case(prop) {
            continue;
        }
        let value = strip_important(value).to_ascii_lowercase();
        if !value.is_empty() {
            return Some(value);
        }
    }
    None
}

fn style_value(page: &WavePage, node: NodeId, prop: &str) -> String {
    if let Some(value) = inline_style_value(page, node, prop) {
        return value;
    }
    page.doc
        .with_computed_style(node, |cv| computed_property(cv, prop))
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

fn display_of(page: &WavePage, node: NodeId) -> String {
    let display = style_value(page, node, "display");
    if !display.is_empty() {
        return display;
    }
    let tag = tag_lower(page, node);
    if matches!(
        tag.as_str(),
        "script"
            | "style"
            | "head"
            | "template"
            | "noscript"
            | "title"
            | "textarea"
            | "select"
            | "option"
    ) {
        return "none".to_owned();
    }
    if matches!(
        tag.as_str(),
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "table"
            | "td"
            | "th"
            | "tr"
            | "ul"
    ) {
        return "block".to_owned();
    }
    "inline".to_owned()
}

fn is_block_display(display: &str) -> bool {
    if display.is_empty() || display == "none" || display == "contents" {
        return false;
    }
    !matches!(
        display,
        "inline" | "inline-block" | "inline-flex" | "inline-grid" | "inline-table"
    )
}

fn is_atomic_tag(tag: &str) -> bool {
    matches!(
        tag,
        "audio"
            | "canvas"
            | "embed"
            | "iframe"
            | "img"
            | "input"
            | "meter"
            | "object"
            | "progress"
            | "select"
            | "textarea"
            | "video"
    )
}

fn is_skipped(page: &WavePage, node: NodeId) -> bool {
    display_of(page, node) == "none" || style_value(page, node, "content-visibility") == "hidden"
}

fn is_leaf(page: &WavePage, node: NodeId) -> bool {
    is_element(page, node) && (is_skipped(page, node) || is_atomic_tag(&tag_lower(page, node)))
}

fn whitespace_mode(page: &WavePage, node: NodeId, inherited: u8) -> u8 {
    let value = style_value(page, node, "white-space");
    if value.is_empty() {
        return inherited;
    }
    match value.as_str() {
        "pre" | "pre-wrap" | "break-spaces" => SEL_WHITESPACE_PRESERVE,
        "pre-line" => SEL_WHITESPACE_PRESERVE_BREAKS,
        _ => SEL_WHITESPACE_COLLAPSE,
    }
}

fn transform_flags(value: &str) -> u8 {
    let mut flags = 0u8;
    if value.contains("uppercase") {
        flags |= 1;
    }
    if value.contains("lowercase") {
        flags |= 2;
    }
    if value.contains("capitalize") {
        flags |= 4;
    }
    flags
}

fn state_in_page(page: &WavePage, element: NodeId, outer: TextState) -> TextState {
    let user_select = style_value(page, element, "user-select");
    let user_select = if user_select == "auto" {
        ""
    } else {
        user_select.as_str()
    };
    let opted = matches!(user_select, "text" | "all" | "contain");
    let selectable = if user_select == "none" {
        false
    } else if opted {
        true
    } else {
        outer.selectable
    };
    let visibility = style_value(page, element, "visibility");
    let visible = visibility.is_empty() || visibility == "visible";
    let mode = whitespace_mode(page, element, outer.mode);
    let transform_value = style_value(page, element, "text-transform");
    let transform = if transform_value.is_empty() {
        outer.transform
    } else {
        transform_flags(&transform_value)
    };
    TextState {
        selectable,
        visible,
        mode,
        transform,
    }
}

fn text_state_at(page: &WavePage, node: Option<NodeId>) -> Option<TextState> {
    let mut ancestors = Vec::new();
    let mut current = node;
    while let Some(id) = current {
        if !is_element(page, id) {
            break;
        }
        ancestors.push(id);
        current = page.parent_node(id);
    }
    ancestors.reverse();
    let mut state = TextState::initial();
    for element in ancestors {
        if is_skipped(page, element) {
            return None;
        }
        state = state_in_page(page, element, state);
    }
    Some(state)
}

fn transform_text(run: &str, transform: u8, before: &str) -> String {
    if transform & 1 != 0 {
        return run.to_uppercase();
    }
    if transform & 2 != 0 {
        return run.to_lowercase();
    }
    if transform & 4 == 0 {
        return run.to_owned();
    }
    let mut out = String::with_capacity(run.len());
    let mut previous = before.chars().last();
    for ch in run.chars() {
        let word_start = ch.is_alphabetic() && !previous.is_some_and(is_word_char);
        if word_start {
            out.extend(ch.to_uppercase());
        } else {
            out.push(ch);
        }
        previous = Some(ch);
    }
    out
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '\'' || ch == '\u{2019}'
}

fn child_at(page: &WavePage, node: NodeId, index: usize) -> Option<NodeId> {
    page.child_nodes(node).get(index).copied()
}

fn edge_child(page: &WavePage, node: NodeId, last: bool) -> Option<NodeId> {
    if last {
        page.last_child(node)
    } else {
        page.first_child(node)
    }
}

fn path_below(page: &WavePage, outer: NodeId, node: NodeId) -> Vec<NodeId> {
    let mut path = Vec::new();
    let mut current = node;
    while current != outer {
        path.push(current);
        let Some(parent) = page.parent_node(current) else {
            break;
        };
        current = parent;
    }
    path.reverse();
    path
}

fn text_beside(page: &WavePage, node: NodeId, forward: bool) -> Option<NodeId> {
    let mut current = node;
    loop {
        let mut next = if forward {
            page.next_sibling(current)
        } else {
            page.prev_sibling(current)
        };
        while let Some(candidate) = next {
            if !is_element(page, candidate) {
                break;
            }
            let display = display_of(page, candidate);
            let tag = tag_lower(page, candidate);
            if tag == "br" || is_block_display(&display) {
                return None;
            }
            if display != "none" && is_atomic_tag(&tag) {
                return Some(candidate);
            }
            let child = edge_child(page, candidate, !forward);
            if display == "none" || child.is_none() {
                break;
            }
            next = child;
        }
        let Some(next_node) = next else {
            let parent = page.parent_node(current)?;
            if !is_element(page, parent) || is_block_display(&display_of(page, parent)) {
                return None;
            }
            current = parent;
            continue;
        };
        if is_text(page, next_node) {
            return Some(next_node);
        }
        current = next_node;
    }
}

fn line_goes_on(page: &WavePage, from: NodeId, offset: usize, forward: bool) -> bool {
    let mut node = from;
    let units = node_text_units(page, from);
    let clamped = offset.min(units.len());
    let mut text = if forward {
        units_to_string(&units[clamped..])
    } else {
        units_to_string(&units[..clamped])
    };
    loop {
        if is_element(page, node) {
            return true;
        }
        let parent = page.parent_node(node);
        let mode = text_state_at(page, parent).map(|state| state.mode);
        if forward && mode == Some(SEL_WHITESPACE_COLLAPSE) {
            text = text
                .trim_start_matches(|ch: char| is_html_space(ch))
                .to_owned();
        }
        if forward && mode == Some(SEL_WHITESPACE_PRESERVE_BREAKS) {
            text = text.trim_start_matches([' ', '\t']).to_owned();
        }
        if !text.is_empty() {
            let ch = if forward {
                text.chars().next().unwrap_or('\0')
            } else {
                text.chars().last().unwrap_or('\0')
            };
            let kept = mode == Some(SEL_WHITESPACE_PRESERVE) && ch != '\n';
            return kept || !is_html_space(ch);
        }
        let Some(next) = text_beside(page, node, forward) else {
            return false;
        };
        node = next;
        text = units_to_string(&node_text_units(page, node));
    }
}

struct RenderedText<'a> {
    page: &'a WavePage,
    out: String,
    pending_space: bool,
    at_line_start: bool,
    pending_breaks: usize,
    after_br: bool,
    after_row: bool,
    first_space: Option<(NodeId, usize)>,
    last_text: Option<(NodeId, usize)>,
    states: HashMap<NodeId, TextState>,
    root_state: TextState,
}

impl<'a> RenderedText<'a> {
    fn new(page: &'a WavePage) -> Self {
        Self {
            page,
            out: String::new(),
            pending_space: false,
            at_line_start: true,
            pending_breaks: 0,
            after_br: false,
            after_row: false,
            first_space: None,
            last_text: None,
            states: HashMap::new(),
            root_state: TextState::initial(),
        }
    }

    fn flush_breaks(&mut self) {
        if self.pending_breaks > 0 {
            for _ in 0..self.pending_breaks {
                self.out.push('\n');
            }
            self.at_line_start = true;
        }
        self.pending_breaks = 0;
    }

    fn starts_line(&self) -> bool {
        if !self.out.is_empty() || self.pending_breaks > 0 {
            return self.at_line_start || self.pending_breaks > 0;
        }
        match self.first_space {
            Some((node, offset)) => !line_goes_on(self.page, node, offset, false),
            None => true,
        }
    }

    fn hold_space(&mut self, node: NodeId, offset: usize) {
        if !self.pending_space {
            self.first_space = Some((node, offset));
        }
        self.pending_space = true;
    }

    fn flush_space(&mut self) {
        if self.pending_space && !self.starts_line() {
            self.out.push(' ');
        }
        self.pending_space = false;
    }

    fn push(&mut self, text: &str) {
        self.flush_breaks();
        self.flush_space();
        self.out.push_str(text);
        self.at_line_start = false;
        self.after_br = false;
        self.after_row = false;
    }

    fn newline(&mut self) {
        self.pending_space = false;
        self.flush_breaks();
        self.out.push('\n');
        self.at_line_start = true;
        self.after_br = false;
    }

    fn block_break(&mut self, count: usize) {
        let had_space = self.pending_space;
        self.pending_space = false;
        if self.out.is_empty() && !had_space {
            return;
        }
        let count = if self.after_br {
            count.saturating_sub(1)
        } else {
            count
        };
        self.pending_breaks = self.pending_breaks.max(count);
    }

    fn row_break(&mut self) {
        self.pending_space = false;
        self.pending_breaks = self.pending_breaks.max(1);
    }

    fn cell_break(&mut self) {
        self.pending_space = false;
        self.flush_breaks();
        self.out.push('\t');
        self.at_line_start = true;
    }

    fn emit_spaces(&mut self, node: NodeId, offset: usize, run: &str, mode: u8) {
        if mode == SEL_WHITESPACE_COLLAPSE {
            self.hold_space(node, offset);
            return;
        }
        let mut chars = run.chars().peekable();
        let mut index = 0usize;
        while let Some(ch) = chars.next() {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                index += 1;
                continue;
            }
            if ch == '\n' || ch == '\r' {
                self.newline();
            } else if mode == SEL_WHITESPACE_PRESERVE {
                self.push(&ch.to_string());
            } else {
                self.hold_space(node, offset + index);
            }
            index += 1;
        }
    }

    fn emit_text(&mut self, node: NodeId, from: usize, to: usize, state: TextState) {
        let units = node_text_units(self.page, node);
        let from = from.min(units.len());
        let to = to.min(units.len()).max(from);
        let data = &units[from..to];
        self.last_text = Some((node, to));
        if !state.selectable || !state.visible {
            if !state.selectable || data.iter().any(|&unit| !is_space_unit(unit)) {
                self.flush_space();
            }
            return;
        }
        let mut index = 0usize;
        while index < data.len() {
            let space = is_space_unit(data[index]);
            let run_start = index;
            while index < data.len() && is_space_unit(data[index]) == space {
                index += 1;
            }
            let run = units_to_string(&data[run_start..index]);
            if space {
                self.emit_spaces(node, from + run_start, &run, state.mode);
            } else {
                self.flush_breaks();
                self.flush_space();
                let before = if self.out.is_empty() {
                    units_to_string(&units[..from + run_start])
                } else {
                    self.out.clone()
                };
                let text = transform_text(&run, state.transform, &before);
                self.push(&text);
            }
        }
    }

    fn state_in(&self, parent: Option<NodeId>) -> TextState {
        parent
            .and_then(|id| self.states.get(&id).copied())
            .unwrap_or(self.root_state)
    }

    fn has_cell_before(&self, cell: NodeId) -> bool {
        let mut current = self.page.prev_sibling(cell);
        while let Some(node) = current {
            if is_element(self.page, node) && display_of(self.page, node) == "table-cell" {
                return true;
            }
            current = self.page.prev_sibling(node);
        }
        false
    }

    fn enter_block(&mut self, element: NodeId, display: &str) {
        if !is_block_display(display) {
            return;
        }
        let count = if tag_lower(self.page, element) == "pre" {
            2
        } else {
            1
        };
        self.block_break(count);
    }

    fn enter(&mut self, element: NodeId) -> bool {
        if is_skipped(self.page, element) {
            return false;
        }
        let outer = self.state_in(self.page.parent_node(element));
        let inner = state_in_page(self.page, element, outer);
        self.states.insert(element, inner);
        let tag = tag_lower(self.page, element);
        if is_atomic_tag(&tag) {
            if !inner.visible {
                return false;
            }
            self.flush_space();
            self.at_line_start = false;
            return false;
        }
        if outer.selectable && tag == "br" {
            self.newline();
            self.after_br = true;
        }
        let display = display_of(self.page, element);
        if display == "table-row" {
            self.row_break();
        } else if display != "table-cell" {
            self.enter_block(element, &display);
        } else if self.has_cell_before(element) {
            self.cell_break();
        }
        true
    }

    fn leave(&mut self, element: NodeId) {
        if !is_element(self.page, element) {
            return;
        }
        let display = display_of(self.page, element);
        if display == "table-row" {
            self.row_break();
            self.after_row = true;
        } else if display != "table-cell" && is_block_display(&display) {
            let tag = tag_lower(self.page, element);
            let count = if tag == "p" || tag == "pre" { 2 } else { 1 };
            self.block_break(count);
        }
    }

    fn finish(mut self) -> String {
        if self.after_row {
            self.flush_breaks();
        }
        let ends = if self.pending_space && self.pending_breaks == 0 {
            self.last_text
        } else {
            None
        };
        if let Some((node, offset)) = ends
            && line_goes_on(self.page, node, offset, true)
        {
            self.flush_space();
        }
        self.out
    }

    fn render(mut self, sn: NodeId, so: usize, en: NodeId, eo: usize) -> String {
        if sn == en && so == eo {
            return String::new();
        }
        let Some(ca) = range_common_ancestor_light(self.page, sn, en) else {
            return String::new();
        };
        let root_source = if is_text(self.page, ca) {
            self.page.parent_node(ca)
        } else {
            Some(ca)
        };
        let Some(root_state) = text_state_at(self.page, root_source) else {
            return String::new();
        };
        self.root_state = root_state;
        if is_text(self.page, ca) {
            self.emit_text(ca, so, eo, root_state);
            return self.finish();
        }
        self.states.insert(ca, root_state);
        let path_to_start = path_below(self.page, ca, sn);
        let path_to_end = path_below(self.page, ca, en);
        let start_leaf = path_to_start
            .iter()
            .copied()
            .find(|&node| is_leaf(self.page, node));
        let end_leaf = path_to_end
            .iter()
            .copied()
            .find(|&node| is_leaf(self.page, node));
        let start_child = if is_text(self.page, sn) {
            Some(sn)
        } else {
            child_at(self.page, sn, so)
        };
        if start_leaf.is_some() && start_leaf == end_leaf {
            return String::new();
        }
        if sn == ca && start_child.is_none() {
            return String::new();
        }
        for &element in &path_to_start {
            if Some(element) == start_leaf {
                break;
            }
            if is_element(self.page, element) {
                let parent = self.page.parent_node(element);
                let outer = self.state_in(parent);
                let state = state_in_page(self.page, element, outer);
                self.states.insert(element, state);
            }
        }
        let stop_before = end_leaf.or_else(|| {
            if is_text(self.page, en) {
                None
            } else {
                child_at(self.page, en, eo)
            }
        });
        let stop_after = if en == ca { None } else { Some(en) };

        let mut node = start_leaf.or(start_child).unwrap_or(sn);
        let mut is_passed = start_leaf.is_some() || start_child.is_none();
        loop {
            if !is_passed {
                if stop_before == Some(node) {
                    break;
                }
                let child = if is_element(self.page, node) && self.enter(node) {
                    edge_child(self.page, node, false)
                } else {
                    None
                };
                if let Some(child) = child {
                    node = child;
                    continue;
                }
                if is_text(self.page, node) {
                    let to = if node == en {
                        eo
                    } else {
                        node_text_units(self.page, node).len()
                    };
                    let from = if node == sn { so } else { 0 };
                    let state = self.state_in(self.page.parent_node(node));
                    self.emit_text(node, from, to, state);
                } else if !is_leaf(self.page, node) {
                    self.leave(node);
                }
            }
            if stop_after == Some(node) {
                break;
            }
            let next = self.page.next_sibling(node);
            is_passed = next.is_none();
            if let Some(next) = next {
                node = next;
                continue;
            }
            let Some(parent) = self.page.parent_node(node) else {
                break;
            };
            if parent == ca {
                break;
            }
            self.leave(parent);
            node = parent;
        }
        self.finish()
    }
}

fn rendered_range_text(page: &WavePage, sn: NodeId, so: usize, en: NodeId, eo: usize) -> String {
    RenderedText::new(page).render(sn, so, en, eo)
}

pub(super) fn selection_modify(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn document_onselectionchange_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(Value::NULL);
    };
    let atom = vm.intern("selectionchange");
    Ok(with_state(|s| {
        s.events.get_inline_handler(TargetKey::Node(node), atom)
    }))
}

fn document_onselectionchange_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let value = arg(args, 0);
    let handler = if is_callable(vm, value) {
        value
    } else {
        Value::NULL
    };
    let atom = vm.intern("selectionchange");
    with_state_mut(|s| {
        s.events
            .set_inline_handler(TargetKey::Node(node), atom, handler)
    });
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
        method "removeRange" => selection_remove_range;
        method "removeAllRanges" => selection_remove_all_ranges;
        method "empty" => selection_remove_all_ranges;
        method "getRangeAt" => selection_get_range_at;
        method "collapse" => selection_collapse;
        method "setPosition" => selection_set_position;
        method "collapseToStart" => selection_collapse_to_start;
        method "collapseToEnd" => selection_collapse_to_end;
        method "extend" => selection_extend;
        method "toString" => selection_to_string;
        method "containsNode" => selection_contains_node;
        method "selectAllChildren" => selection_select_all_children;
        method "deleteFromDocument" => selection_delete_from_document;
        readonly "isCollapsed" => selection_is_collapsed_getter;
        readonly "type" => selection_type_getter;
        readonly "direction" => selection_direction_getter;
        readonly "anchorNode" => selection_anchor_node_getter;
        readonly "anchorOffset" => selection_anchor_offset_getter;
        readonly "focusNode" => selection_focus_node_getter;
        readonly "focusOffset" => selection_focus_offset_getter;
        method "setBaseAndExtent" => selection_set_base_and_extent;
        method "modify" => selection_modify;
    }
}

const SELECTION_PATCH_JS: &str = r##"(function(g, ks) {
"use strict";
var slotGet = ks.slotGet, slotSet = ks.slotSet, slotHas = ks.slotHas, slotDelete = ks.slotDelete;
var applyFn = g.Reflect.apply;
var O = g.Object, defineProperty = O.defineProperty, gopd = O.getOwnPropertyDescriptor;
var hasOwnProperty = O.prototype.hasOwnProperty;
var hasOwn = function(o, k) { return applyFn(hasOwnProperty, o, [k]); };
function slotMap(name) {
  return {
    get: function(o) { return slotGet(o, name); },
    set: function(o, v) { slotSet(o, name, v); },
    has: function(o) { return slotHas(o, name); },
    "delete": function(o) { return slotDelete(o, name); }
  };
}
function setMeta(fn, name, len) {
  try { defineProperty(fn, "length", { value: len, writable: false, enumerable: false, configurable: true }); } catch (e) {}
  try { defineProperty(fn, "name", { value: name, writable: false, enumerable: false, configurable: true }); } catch (e) {}
  return fn;
}
function isSelection(o) {
  return o !== null && typeof o === "object" && slotHas(o, "__ks_ranges");
}
function isShadowRoot(v) {
  try { return v !== null && typeof v === "object" && v.nodeType === 11 && !!v.host; } catch (e) { return false; }
}
function nodeIndex(node) {
  try {
    var parent = node.parentNode;
    if (!parent) return -1;
    var list = parent.childNodes;
    if (!list) return -1;
    for (var i = 0; i < list.length; i++) {
      if (list[i] === node) return i;
    }
  } catch (e) {}
  return -1;
}
function composedRootOf(node) {
  var cur = node, hops = 0;
  while (cur && hops++ < 1000) {
    var parent = null;
    try { parent = cur.parentNode; } catch (e) { parent = null; }
    if (!parent) return cur;
    cur = parent;
  }
  return cur;
}
function isShadowIncludingAncestor(anc, of) {
  var cur = of, hops = 0;
  while (cur && hops++ < 1000) {
    if (cur === anc) return true;
    var parent = null;
    try { parent = cur.parentNode; } catch (e) { parent = null; }
    if (!parent && isShadowRoot(cur)) parent = cur.host;
    cur = parent;
  }
  return false;
}
function composedPath(node) {
  var path = [], cur = node, hops = 0;
  while (cur && hops++ < 1000) {
    path.push(cur);
    var parent = null;
    try { parent = cur.parentNode; } catch (e) { parent = null; }
    if (!parent && isShadowRoot(cur)) parent = cur.host;
    cur = parent || null;
  }
  path.reverse();
  return path;
}
function compareComposed(aNode, aOff, bNode, bOff) {
  if (aNode === bNode) return aOff < bOff ? -1 : aOff > bOff ? 1 : 0;
  if (!aNode || !bNode) return NaN;
  var pathA = composedPath(aNode), pathB = composedPath(bNode);
  if (!pathA.length || !pathB.length || pathA[0] !== pathB[0]) return NaN;
  var depth = -1;
  for (var i = 0; i < pathA.length; i++) {
    if (pathA[i] !== pathB[i]) { depth = i; break; }
  }
  var inA = depth < 0 ? undefined : pathA[depth];
  var inB = pathB[depth < 0 ? pathA.length : depth];
  if (inA && inB) {
    if (isShadowRoot(inA)) return -1;
    if (isShadowRoot(inB)) return 1;
    return nodeIndex(inA) < nodeIndex(inB) ? -1 : 1;
  }
  var indexOf = function(n) { return isShadowRoot(n) ? -1 : nodeIndex(n); };
  if (inB) return aOff <= indexOf(inB) ? -1 : 1;
  if (inA && bOff <= indexOf(inA)) return 1;
  return -1;
}
function rescopePoint(node, offset, roots, bias) {
  var cur = node, off = offset, hops = 0;
  while (cur && hops++ < 1000) {
    var root = composedRootOf(cur);
    if (!isShadowRoot(root)) break;
    var opted = false;
    for (var i = 0; i < roots.length; i++) {
      if (isShadowIncludingAncestor(root, roots[i])) { opted = true; break; }
    }
    if (opted) break;
    var host = root.host;
    var parent = null;
    try { parent = host ? host.parentNode : null; } catch (e) { parent = null; }
    if (!parent) break;
    off = nodeIndex(host) + bias;
    cur = parent;
  }
  return cur ? [cur, off] : null;
}
function isTextNode(node) {
  try { return node !== null && node !== undefined && node.nodeType === 3; } catch (e) { return false; }
}
function flatTreeRootOf(node) {
  var cur = node, hops = 0;
  while (cur && hops++ < 1000) {
    var slot = null;
    try { slot = cur.assignedSlot || null; } catch (e) { slot = null; }
    if (!slot) break;
    cur = slot;
  }
  return composedRootOf(cur);
}
function isInDocument(node) {
  var cur = node, hops = 0;
  while (cur && hops++ < 1000) {
    if (cur === g.document) return true;
    var parent = null;
    try { parent = cur.parentNode; } catch (e) { parent = null; }
    if (!parent && isShadowRoot(cur)) {
      try { parent = cur.host; } catch (e) { parent = null; }
    }
    cur = parent || null;
  }
  return false;
}
function toULong(value) {
  var n = Number(value);
  if (n !== n || n === Infinity || n === -Infinity || n === 0) return 0;
  n = Math.trunc(n);
  n = n % 4294967296;
  if (n < 0) n += 4294967296;
  return n;
}
var selState = slotMap("__ks_selState");
function getRanges(sel) { return slotGet(sel, "__ks_ranges"); }
function hasSelectionRange(sel) {
  try {
    var arr = getRanges(sel);
    return !!(arr && arr.length > 0);
  } catch (e) { return false; }
}
function activeState(sel) {
  if (!hasSelectionRange(sel)) return null;
  return selState.get(sel) || null;
}
function setBackward(sel, backward) {
  slotSet(sel, "__ks_backward", backward ? true : false);
}
function legacyCollapsed(st) {
  return st.legacyStartNode === st.legacyEndNode && st.legacyStartOffset === st.legacyEndOffset;
}
function applyLegacyForComposed(st) {
  if (composedRootOf(st.startNode) === composedRootOf(st.endNode)) {
    st.legacyStartNode = st.startNode;
    st.legacyStartOffset = st.startOffset;
    st.legacyEndNode = st.endNode;
    st.legacyEndOffset = st.endOffset;
  } else {
    st.legacyStartNode = st.endNode;
    st.legacyStartOffset = st.endOffset;
    st.legacyEndNode = st.endNode;
    st.legacyEndOffset = st.endOffset;
  }
}
function readRangeEndpoints(range) {
  return {
    startNode: range.startContainer,
    startOffset: range.startOffset,
    endNode: range.endContainer,
    endOffset: range.endOffset
  };
}
function snapshotSelection(sel) {
  if (!hasSelectionRange(sel)) return null;
  try { return readRangeEndpoints(getRanges(sel)[0]); } catch (e) { return null; }
}
function samePoints(a, b) {
  return !!a && !!b && a.startNode === b.startNode && a.startOffset === b.startOffset
    && a.endNode === b.endNode && a.endOffset === b.endOffset;
}
function setLegacyFromRange(st, pts) {
  st.legacyStartNode = pts.startNode;
  st.legacyStartOffset = pts.startOffset;
  st.legacyEndNode = pts.endNode;
  st.legacyEndOffset = pts.endOffset;
}
function setAnchorFocusFromLegacy(st) {
  st.anchorNode = st.backward ? st.legacyEndNode : st.legacyStartNode;
  st.anchorOffset = st.backward ? st.legacyEndOffset : st.legacyStartOffset;
  st.focusNode = st.backward ? st.legacyStartNode : st.legacyEndNode;
  st.focusOffset = st.backward ? st.legacyStartOffset : st.legacyEndOffset;
}
function storeComposed(sel, anchorNode, anchorOffset, focusNode, focusOffset) {
  var cmp = compareComposed(anchorNode, anchorOffset, focusNode, focusOffset);
  var backward = cmp > 0;
  var st = {
    startNode: backward ? focusNode : anchorNode,
    startOffset: backward ? focusOffset : anchorOffset,
    endNode: backward ? anchorNode : focusNode,
    endOffset: backward ? anchorOffset : focusOffset,
    backward: backward,
    anchorNode: anchorNode,
    anchorOffset: anchorOffset,
    focusNode: focusNode,
    focusOffset: focusOffset,
    legacyFromRange: false,
    legacyStartNode: null,
    legacyStartOffset: 0,
    legacyEndNode: null,
    legacyEndOffset: 0
  };
  applyLegacyForComposed(st);
  selState.set(sel, st);
  setBackward(sel, backward);
  return st;
}
function storeFromRange(sel, range, backwardHint) {
  var pts = readRangeEndpoints(range);
  if (!pts.startNode || !pts.endNode) {
    selState.delete(sel);
    return null;
  }
  var backward = !!backwardHint;
  var st = {
    startNode: pts.startNode,
    startOffset: pts.startOffset,
    endNode: pts.endNode,
    endOffset: pts.endOffset,
    backward: backward,
    anchorNode: backward ? pts.endNode : pts.startNode,
    anchorOffset: backward ? pts.endOffset : pts.startOffset,
    focusNode: backward ? pts.startNode : pts.endNode,
    focusOffset: backward ? pts.startOffset : pts.endOffset,
    legacyFromRange: true,
    legacyStartNode: pts.startNode,
    legacyStartOffset: pts.startOffset,
    legacyEndNode: pts.endNode,
    legacyEndOffset: pts.endOffset
  };
  selState.set(sel, st);
  setBackward(sel, backward);
  return st;
}
function clearRangeSelection(sel) {
  try {
    var arr = getRanges(sel);
    if (arr) arr.length = 0;
  } catch (e) {}
  selState.delete(sel);
}
function makeCollapsedRange(node, offset) {
  var range = g.document.createRange();
  range.setStart(node, offset);
  range.setEnd(node, offset);
  return range;
}
function maybeThrowNestedShadow(st) {
  if (!legacyCollapsed(st) || !isTextNode(st.legacyStartNode)) return;
  var flatRoot = flatTreeRootOf(st.legacyStartNode);
  if (!isShadowRoot(flatRoot)) return;
  var host = null;
  try { host = flatRoot.host || null; } catch (e) { host = null; }
  if (!host) return;
  if (composedRootOf(host) === g.document) return;
  if (composedRootOf(st.startNode) === g.document
      && composedRootOf(st.endNode) !== g.document) {
    throw new g.DOMException("Selection.getRangeAt: index out of range", "IndexSizeError");
  }
}
function selectedSelectionForRange(range) {
  var sel = null;
  try { sel = typeof g.getSelection === "function" ? g.getSelection() : null; } catch (e) { return null; }
  if (!sel || !isSelection(sel)) return null;
  var arr = null;
  try { arr = getRanges(sel); } catch (e) { return null; }
  if (!arr || arr.length === 0 || arr[0] !== range) return null;
  return sel;
}
function syncRangeMutation(sel, range, kind) {
  var pts = null;
  try { pts = readRangeEndpoints(range); } catch (e) { return; }
  if (!pts.startNode || !pts.endNode
      || !isInDocument(pts.startNode) || !isInDocument(pts.endNode)) {
    clearRangeSelection(sel);
    return;
  }
  var st = selState.get(sel);
  if (!st) {
    var backward = false;
    try { backward = !!slotGet(sel, "__ks_backward"); } catch (e) { backward = false; }
    st = {
      startNode: pts.startNode,
      startOffset: pts.startOffset,
      endNode: pts.endNode,
      endOffset: pts.endOffset,
      backward: backward,
      anchorNode: backward ? pts.endNode : pts.startNode,
      anchorOffset: backward ? pts.endOffset : pts.startOffset,
      focusNode: backward ? pts.startNode : pts.endNode,
      focusOffset: backward ? pts.startOffset : pts.endOffset,
      legacyFromRange: true,
      legacyStartNode: pts.startNode,
      legacyStartOffset: pts.startOffset,
      legacyEndNode: pts.endNode,
      legacyEndOffset: pts.endOffset
    };
    selState.set(sel, st);
    return;
  }
  st.legacyFromRange = true;
  setLegacyFromRange(st, pts);
  if (kind === "both") {
    st.startNode = pts.startNode;
    st.startOffset = pts.startOffset;
    st.endNode = pts.endNode;
    st.endOffset = pts.endOffset;
  } else if (kind === "start") {
    st.startNode = pts.startNode;
    st.startOffset = pts.startOffset;
    if (compareComposed(st.startNode, st.startOffset, st.endNode, st.endOffset) > 0) {
      st.endNode = st.startNode;
      st.endOffset = st.startOffset;
    }
  } else {
    st.endNode = pts.endNode;
    st.endOffset = pts.endOffset;
    if (compareComposed(st.startNode, st.startOffset, st.endNode, st.endOffset) > 0) {
      st.startNode = st.endNode;
      st.startOffset = st.endOffset;
    }
  }
  setAnchorFocusFromLegacy(st);
}
function shadowRootsOption(options) {
  var roots = [];
  if (options === undefined || options === null) return roots;
  if (typeof options !== "object" && typeof options !== "function") {
    throw new g.TypeError("Failed to execute 'getComposedRanges' on 'Selection': options is not an object.");
  }
  var named = options.shadowRoots;
  if (named === undefined || named === null) return roots;
  if (!g.Array.isArray(named)) {
    if (typeof named !== "object" || typeof named.length !== "number") {
      throw new g.TypeError("Failed to execute 'getComposedRanges' on 'Selection': shadowRoots is not a sequence.");
    }
  }
  for (var i = 0; i < named.length; i++) {
    var candidate = named[i];
    if (!isShadowRoot(candidate)) {
      throw new g.TypeError("Failed to execute 'getComposedRanges' on 'Selection': parameter is not of type 'ShadowRoot'.");
    }
    roots.push(candidate);
  }
  return roots;
}

var selCtor = g.Selection;
var selProto = selCtor && selCtor.prototype;
function defineSelMethod(name, length, fn) {
  setMeta(fn, name, length);
  defineProperty(selProto, name, { value: fn, writable: true, enumerable: true, configurable: true });
}
if (selProto) {
  var attrs = ["anchorNode", "anchorOffset", "focusNode", "focusOffset", "isCollapsed", "rangeCount", "type", "direction"];
  for (var a = 0; a < attrs.length; a++) {
    (function(name) {
      var desc = gopd(selProto, name);
      if (!desc || typeof desc.get !== "function") return;
      var orig = desc.get;
      var wrapped = function() {
        if (!isSelection(this)) throw new g.TypeError("Illegal invocation");
        var st = activeState(this);
        if (st && (st.legacyFromRange
            || composedRootOf(st.startNode) === composedRootOf(st.endNode))) {
          return applyFn(orig, this, []);
        }
        if (st) {
          if (name === "anchorNode") return st.backward ? st.legacyEndNode : st.legacyStartNode;
          if (name === "anchorOffset") return st.backward ? st.legacyEndOffset : st.legacyStartOffset;
          if (name === "focusNode") return st.backward ? st.legacyStartNode : st.legacyEndNode;
          if (name === "focusOffset") return st.backward ? st.legacyStartOffset : st.legacyEndOffset;
          if (name === "isCollapsed") return legacyCollapsed(st);
          if (name === "rangeCount") return 1;
          if (name === "type") return legacyCollapsed(st) ? "Caret" : "Range";
          if (name === "direction") return st.backward ? "backward" : "forward";
        }
        return applyFn(orig, this, []);
      };
      setMeta(wrapped, "get " + name, 0);
      defineProperty(selProto, name, { get: wrapped, enumerable: true, configurable: true });
    })(attrs[a]);
  }
  var ops = [
    ["addRange", 1], ["collapse", 1], ["collapseToEnd", 0], ["collapseToStart", 0],
    ["containsNode", 1], ["deleteFromDocument", 0], ["empty", 0], ["extend", 1],
    ["getComposedRanges", 0], ["getRangeAt", 1], ["modify", 0],
    ["removeAllRanges", 0], ["removeRange", 1], ["selectAllChildren", 1],
    ["setBaseAndExtent", 4], ["setPosition", 1], ["toString", 0]
  ];
  for (var p = 0; p < ops.length; p++) {
    (function(name, length) {
      var desc = gopd(selProto, name);
      if (!desc || typeof desc.value !== "function") return;
      var orig = desc.value;
      var wrapped = function() {
        if (!isSelection(this)) throw new g.TypeError("Illegal invocation");
        return applyFn(orig, this, arguments);
      };
      setMeta(wrapped, name, length);
      defineProperty(selProto, name, { value: wrapped, writable: true, enumerable: true, configurable: true });
    })(ops[p][0], ops[p][1]);
  }
  var brandSetBaseAndExtent = selProto.setBaseAndExtent;
  var brandRemoveAllRanges = selProto.removeAllRanges;
  var brandEmpty = selProto.empty;
  var brandAddRange = selProto.addRange;
  var brandRemoveRange = selProto.removeRange;
  var brandCollapse = selProto.collapse;
  var brandSetPosition = selProto.setPosition;
  var brandCollapseToStart = selProto.collapseToStart;
  var brandCollapseToEnd = selProto.collapseToEnd;
  var brandExtend = selProto.extend;
  var brandSelectAllChildren = selProto.selectAllChildren;
  var brandDeleteFromDocument = selProto.deleteFromDocument;
  var nativeGetRangeAt = selProto.getRangeAt;
  if (brandSetBaseAndExtent) {
    defineSelMethod("setBaseAndExtent", 4, function setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset) {
      var result = applyFn(brandSetBaseAndExtent, this, arguments);
      if (isInDocument(anchorNode) && isInDocument(focusNode)) {
        storeComposed(this, anchorNode, toULong(anchorOffset), focusNode, toULong(focusOffset));
      }
      return result;
    });
  }
  if (brandRemoveAllRanges) {
    defineSelMethod("removeAllRanges", 0, function removeAllRanges() {
      var result = applyFn(brandRemoveAllRanges, this, arguments);
      selState.delete(this);
      return result;
    });
  }
  if (brandEmpty) {
    defineSelMethod("empty", 0, function empty() {
      var result = applyFn(brandEmpty, this, arguments);
      selState.delete(this);
      return result;
    });
  }
  if (brandAddRange) {
    defineSelMethod("addRange", 1, function addRange(range) {
      var had = hasSelectionRange(this);
      var result = applyFn(brandAddRange, this, arguments);
      if (!had && getRanges(this) && getRanges(this)[0] === range) {
        storeFromRange(this, range, false);
      }
      return result;
    });
  }
  if (brandRemoveRange) {
    defineSelMethod("removeRange", 1, function removeRange(range) {
      var result = applyFn(brandRemoveRange, this, arguments);
      if (!hasSelectionRange(this)) selState.delete(this);
      return result;
    });
  }
  if (brandCollapse) {
    defineSelMethod("collapse", 1, function collapse(node, offset) {
      var before = snapshotSelection(this);
      var oldState = selState.get(this);
      var result = applyFn(brandCollapse, this, arguments);
      if (!hasSelectionRange(this)) {
        selState.delete(this);
        return result;
      }
      var after = snapshotSelection(this);
      if (before && samePoints(before, after) && oldState) return result;
      storeFromRange(this, getRanges(this)[0], false);
      return result;
    });
  }
  if (brandSetPosition) {
    defineSelMethod("setPosition", 1, function setPosition(node, offset) {
      var before = snapshotSelection(this);
      var oldState = selState.get(this);
      var result = applyFn(brandSetPosition, this, arguments);
      if (!hasSelectionRange(this)) {
        selState.delete(this);
        return result;
      }
      var after = snapshotSelection(this);
      if (before && samePoints(before, after) && oldState) return result;
      storeFromRange(this, getRanges(this)[0], false);
      return result;
    });
  }
  if (brandCollapseToStart) {
    defineSelMethod("collapseToStart", 0, function collapseToStart() {
      var result = applyFn(brandCollapseToStart, this, arguments);
      if (hasSelectionRange(this)) storeFromRange(this, getRanges(this)[0], false);
      else selState.delete(this);
      return result;
    });
  }
  if (brandCollapseToEnd) {
    defineSelMethod("collapseToEnd", 0, function collapseToEnd() {
      var result = applyFn(brandCollapseToEnd, this, arguments);
      if (hasSelectionRange(this)) storeFromRange(this, getRanges(this)[0], false);
      else selState.delete(this);
      return result;
    });
  }
  if (brandExtend) {
    defineSelMethod("extend", 1, function extend(node, offset) {
      var before = snapshotSelection(this);
      var oldState = selState.get(this);
      var oldBackward = false;
      try { oldBackward = !!slotGet(this, "__ks_backward"); } catch (e) { oldBackward = false; }
      var result = applyFn(brandExtend, this, arguments);
      if (!hasSelectionRange(this)) {
        selState.delete(this);
        return result;
      }
      if (!isInDocument(node)) return result;
      var after = snapshotSelection(this);
      if (before && samePoints(before, after) && oldState) return result;
      var anchorNode, anchorOffset;
      if (oldState) {
        anchorNode = oldState.anchorNode;
        anchorOffset = oldState.anchorOffset;
      } else if (before) {
        anchorNode = oldBackward ? before.endNode : before.startNode;
        anchorOffset = oldBackward ? before.endOffset : before.startOffset;
      } else {
        anchorNode = after.startNode;
        anchorOffset = after.startOffset;
      }
      if (anchorNode && composedRootOf(anchorNode) !== composedRootOf(node)) {
        try { if (brandCollapse) applyFn(brandCollapse, this, [node, toULong(offset)]); } catch (e) {}
        storeComposed(this, node, toULong(offset), node, toULong(offset));
        return result;
      }
      storeComposed(this, anchorNode, anchorOffset, node, toULong(offset));
      return result;
    });
  }
  if (brandSelectAllChildren) {
    defineSelMethod("selectAllChildren", 1, function selectAllChildren(node) {
      var result = applyFn(brandSelectAllChildren, this, arguments);
      if (hasSelectionRange(this)) storeFromRange(this, getRanges(this)[0], false);
      else selState.delete(this);
      return result;
    });
  }
  if (brandDeleteFromDocument) {
    defineSelMethod("deleteFromDocument", 0, function deleteFromDocument() {
      var oldState = selState.get(this);
      var result = applyFn(brandDeleteFromDocument, this, arguments);
      if (hasSelectionRange(this)) {
        storeFromRange(this, getRanges(this)[0], oldState ? oldState.backward : false);
      } else {
        selState.delete(this);
      }
      return result;
    });
  }
  if (nativeGetRangeAt) {
    defineSelMethod("getRangeAt", 1, function getRangeAt(index) {
      if (!isSelection(this)) throw new g.TypeError("Illegal invocation");
      var st = activeState(this);
      if (st && arguments.length >= 1) {
        var idx = toULong(index);
        if (idx === 0 && legacyCollapsed(st)) maybeThrowNestedShadow(st);
        if (idx === 0 && !st.legacyFromRange
            && composedRootOf(st.startNode) !== composedRootOf(st.endNode)) {
          return makeCollapsedRange(st.legacyStartNode, st.legacyStartOffset);
        }
      }
      return applyFn(nativeGetRangeAt, this, arguments);
    });
  }
  defineSelMethod("getComposedRanges", 0, function getComposedRanges(options) {
    if (!isSelection(this)) throw new g.TypeError("Illegal invocation");
    var roots = shadowRootsOption(options);
    var st = activeState(this);
    if (!st && hasSelectionRange(this)) {
      try {
        storeFromRange(this, getRanges(this)[0], false);
        st = selState.get(this);
      } catch (e) { st = null; }
    }
    if (!st) return [];
    if (!isInDocument(st.startNode) || !isInDocument(st.endNode)) return [];
    var sp = rescopePoint(st.startNode, st.startOffset, roots, 0);
    var ep = rescopePoint(st.endNode, st.endOffset, roots, 1);
    if (!sp || !ep) return [];
    if (typeof g.StaticRange === "function") {
      try {
        return [new g.StaticRange({
          startContainer: sp[0], startOffset: sp[1],
          endContainer: ep[0], endOffset: ep[1]
        })];
      } catch (e) {}
    }
    return [];
  });
  try {
    var tagSymbol = g.Symbol && g.Symbol.toStringTag;
    if (tagSymbol) defineProperty(selProto, tagSymbol, { value: "Selection", writable: false, enumerable: false, configurable: true });
  } catch (e) {}
  try { defineProperty(selCtor, "name", { value: "Selection", writable: false, enumerable: false, configurable: true }); } catch (e) {}
  try { defineProperty(selCtor, "length", { value: 0, writable: false, enumerable: false, configurable: true }); } catch (e) {}
}

var rangeProto = g.Range && g.Range.prototype;
if (rangeProto) {
  var rangeMethods = [
    ["setStart", "start"], ["setEnd", "end"],
    ["setStartBefore", "start"], ["setStartAfter", "start"],
    ["setEndBefore", "end"], ["setEndAfter", "end"],
    ["selectNode", "both"], ["selectNodeContents", "both"], ["collapse", "both"]
  ];
  for (var rm = 0; rm < rangeMethods.length; rm++) {
    (function(name, kind) {
      var desc = gopd(rangeProto, name);
      if (!desc || typeof desc.value !== "function") return;
      var orig = desc.value;
      var origLength = typeof orig.length === "number" ? orig.length : 0;
      var wrapped = function() {
        var sel = selectedSelectionForRange(this);
        var result = applyFn(orig, this, arguments);
        if (sel) syncRangeMutation(sel, this, kind);
        return result;
      };
      setMeta(wrapped, name, origLength);
      defineProperty(rangeProto, name, {
        value: wrapped,
        writable: desc.writable !== false,
        enumerable: !!desc.enumerable,
        configurable: desc.configurable !== false
      });
    })(rangeMethods[rm][0], rangeMethods[rm][1]);
  }
  var rangeSetters = [
    ["startContainer", "start"], ["startOffset", "start"],
    ["endContainer", "end"], ["endOffset", "end"]
  ];
  for (var rs = 0; rs < rangeSetters.length; rs++) {
    (function(name, kind) {
      var desc = gopd(rangeProto, name);
      if (!desc || typeof desc.set !== "function") return;
      var origSet = desc.set;
      var wrapped = function(value) {
        var sel = selectedSelectionForRange(this);
        var result = applyFn(origSet, this, [value]);
        if (sel) syncRangeMutation(sel, this, kind);
        return result;
      };
      setMeta(wrapped, "set " + name, 1);
      defineProperty(rangeProto, name, {
        get: desc.get,
        set: wrapped,
        enumerable: !!desc.enumerable,
        configurable: desc.configurable !== false
      });
    })(rangeSetters[rs][0], rangeSetters[rs][1]);
  }
}

var docProto = g.Document && g.Document.prototype;
if (docProto) {
  (function() {
    var desc = gopd(docProto, "getSelection");
    if (!desc || typeof desc.value !== "function") return;
    var orig = desc.value;
    var wrapped = function getSelection() {
      if (!(this instanceof g.Document)) throw new g.TypeError("Illegal invocation");
      return applyFn(orig, this, []);
    };
    setMeta(wrapped, "getSelection", 0);
    defineProperty(docProto, "getSelection", { value: wrapped, writable: true, enumerable: true, configurable: true });
  })();
}
if (typeof g.getSelection === "function") {
  (function() {
    var orig = g.getSelection;
    var wrapped = function getSelection() {
      if (this !== undefined && this !== null && this !== g && this !== g.window && this !== g.self) {
        throw new g.TypeError("Illegal invocation");
      }
      return applyFn(orig, g, []);
    };
    setMeta(wrapped, "getSelection", 0);
    try { defineProperty(g, "getSelection", { value: wrapped, writable: true, enumerable: true, configurable: true }); } catch (e) {}
  })();
}

var handlerAttrStore = slotMap("__ks_handlerAttrStore");
function checkBrand(receiver, ctor) {
  if (!ctor || receiver === null || receiver === undefined) throw new g.TypeError("Illegal invocation");
  var ok = false;
  try { ok = receiver instanceof ctor; } catch (e) { ok = false; }
  if (!ok) throw new g.TypeError("Illegal invocation");
}
function installEventHandlerAttr(proto, type, ctor, isGlobal) {
  if (!proto) return;
  var name = "on" + type;
  var getter, setter;
  var bindTarget = function(self) {
    if (isGlobal) {
      if (self === undefined || self === null || self === g || self === g.window || self === g.self) return g;
      throw new g.TypeError("Illegal invocation");
    }
    checkBrand(self, ctor);
    return self;
  };
  var existing = gopd(proto, name);
  if (existing && typeof existing.get === "function") {
    var origGet = existing.get;
    var origSet = existing.set;
    getter = function() {
      var target = bindTarget(this);
      return applyFn(origGet, target, []);
    };
    setMeta(getter, "get " + name, 0);
    if (typeof origSet === "function") {
      setter = function(value) {
        var target = bindTarget(this);
        return applyFn(origSet, target, [value]);
      };
      setMeta(setter, "set " + name, 1);
    }
  } else {
    getter = function() {
      var target = bindTarget(this);
      var map = handlerAttrStore.get(target);
      return map && map["h:" + type] !== undefined ? map["h:" + type] : null;
    };
    setter = function(value) {
      var target = bindTarget(this);
      var map = handlerAttrStore.get(target);
      if (!map) { map = {}; handlerAttrStore.set(target, map); }
      var key = "l:" + type;
      if (map[key] && typeof target.removeEventListener === "function") {
        try { target.removeEventListener(type, map[key]); } catch (e) {}
      }
      map[key] = null;
      var handler = typeof value === "function" ? value : null;
      map["h:" + type] = handler;
      if (handler && typeof target.addEventListener === "function") {
        var wrapper = function(ev) {
          var current = map["h:" + type];
          if (typeof current === "function") return applyFn(current, target, [ev]);
          return null;
        };
        map[key] = wrapper;
        try { target.addEventListener(type, wrapper); } catch (e) {}
      }
    };
    setMeta(getter, "get " + name, 0);
    setMeta(setter, "set " + name, 1);
  }
  try { defineProperty(proto, name, { get: getter, set: setter, enumerable: true, configurable: true }); } catch (e) {}
}
installEventHandlerAttr(g.Document && g.Document.prototype, "selectionchange", g.Document, false);
installEventHandlerAttr(g.Document && g.Document.prototype, "selectstart", g.Document, false);
installEventHandlerAttr(g.HTMLElement && g.HTMLElement.prototype, "selectionchange", g.HTMLElement, false);
installEventHandlerAttr(g.HTMLElement && g.HTMLElement.prototype, "selectstart", g.HTMLElement, false);
installEventHandlerAttr(g, "selectionchange", null, true);
installEventHandlerAttr(g, "selectstart", null, true);

var pendingSelectionChange = slotMap("__ks_pendingSelectionChange");
function scheduleControlSelectionChange(el) {
  if (!el || (typeof el !== "object" && typeof el !== "function")) return;
  if (pendingSelectionChange.get(el) === true) return;
  pendingSelectionChange.set(el, true);
  g.setTimeout(function() {
    pendingSelectionChange["delete"](el);
    var target = el;
    try {
      var root = el.getRootNode ? el.getRootNode() : null;
      if (root && root.nodeType === 11 && root.host) target = g.document;
    } catch (e) {}
    try {
      var ev = new g.Event("selectionchange", { bubbles: true, cancelable: false });
      target.dispatchEvent(ev);
    } catch (e) {}
  }, 0);
}
function patchTextControl(proto) {
  if (!proto) return;
  var startDesc = gopd(proto, "selectionStart");
  var endDesc = gopd(proto, "selectionEnd");
  var dirDesc = gopd(proto, "selectionDirection");
  var startGet = startDesc && startDesc.get;
  var endGet = endDesc && endDesc.get;
  var dirGet = dirDesc && dirDesc.get;
  var startSet = startDesc && startDesc.set;
  var endSet = endDesc && endDesc.set;
  var dirSet = dirDesc && dirDesc.set;
  function readState(el) {
    try {
      var s = applyFn(startGet, el, []);
      if (s === null || s === undefined) return null;
      var e = endGet ? applyFn(endGet, el, []) : null;
      var d = dirGet ? applyFn(dirGet, el, []) : null;
      return [s, e, d];
    } catch (err) { return null; }
  }
  function fireIfChanged(el, before) {
    var after = readState(el);
    if (!before || !after) return;
    if (before[0] !== after[0] || before[1] !== after[1] || before[2] !== after[2]) {
      scheduleControlSelectionChange(el);
    }
  }
  if (startGet && startSet) {
    var newStartSet = function selectionStart(value) {
      var before = readState(this);
      var result = applyFn(startSet, this, [value]);
      fireIfChanged(this, before);
      return result;
    };
    setMeta(newStartSet, "set selectionStart", 1);
    defineProperty(proto, "selectionStart", { get: startGet, set: newStartSet, enumerable: startDesc.enumerable !== false, configurable: true });
  }
  if (endGet && endSet) {
    var newEndSet = function selectionEnd(value) {
      var before = readState(this);
      var result = applyFn(endSet, this, [value]);
      fireIfChanged(this, before);
      return result;
    };
    setMeta(newEndSet, "set selectionEnd", 1);
    defineProperty(proto, "selectionEnd", { get: endGet, set: newEndSet, enumerable: endDesc.enumerable !== false, configurable: true });
  }
  if (dirGet && dirSet) {
    var newDirSet = function selectionDirection(value) {
      var before = readState(this);
      var result = applyFn(dirSet, this, [value]);
      fireIfChanged(this, before);
      return result;
    };
    setMeta(newDirSet, "set selectionDirection", 1);
    defineProperty(proto, "selectionDirection", { get: dirGet, set: newDirSet, enumerable: dirDesc.enumerable !== false, configurable: true });
  }
  var methodArity = { setSelectionRange: 2, select: 0, setRangeText: 1 };
  var methodNames = ["setSelectionRange", "select", "setRangeText"];
  for (var i = 0; i < methodNames.length; i++) {
    (function(name) {
      var desc = gopd(proto, name);
      if (!desc || typeof desc.value !== "function") return;
      var orig = desc.value;
      var wrapped = function() {
        var before = readState(this);
        var result = applyFn(orig, this, arguments);
        fireIfChanged(this, before);
        return result;
      };
      setMeta(wrapped, name, methodArity[name]);
      defineProperty(proto, name, {
        value: wrapped,
        writable: desc.writable !== false,
        enumerable: !!desc.enumerable,
        configurable: desc.configurable !== false
      });
    })(methodNames[i]);
  }
}
patchTextControl(g.HTMLInputElement && g.HTMLInputElement.prototype);
patchTextControl(g.HTMLTextAreaElement && g.HTMLTextAreaElement.prototype);
try {
  if (g.document && typeof g.document.addEventListener === "function") {
    g.document.addEventListener("input", function(ev) {
      var target = ev && ev.target;
      if (!target || (typeof target !== "object" && typeof target !== "function")) return;
      var tag = String(target.localName || "").toLowerCase();
      if (tag !== "input" && tag !== "textarea") return;
      var type = String(target.type || "").toLowerCase();
      if (type === "checkbox" || type === "radio" || type === "file") return;
      scheduleControlSelectionChange(target);
    }, true);
  }
} catch (e) {}
})"##;

fn install_selection_patch(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if crate::state::private_global(vm, "__ks_selection_patch_installed").is_some() {
        return;
    }
    crate::state::declare_private_global(vm, "__ks_selection_patch_installed", Value::TRUE);
    let hooks = crate::state::hooks_object(vm);
    let global = vm
        .global_object
        .map(Value::from_object)
        .unwrap_or(Value::UNDEFINED);
    if let Ok(func) = vm.eval_source(SELECTION_PATCH_JS, host) {
        let _ = vm.call_value(func, Value::UNDEFINED, &[global, hooks], host);
    }
}

pub(super) fn install_selection(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.selection = Some(proto));
    install_selection_ctor(vm, host, proto);
    let tag = str_value(vm, "Selection");
    install_symbol_data(vm, host, proto, "toStringTag", tag);
    install_selection_proto(vm, host, proto);
    if let Ok(Some(doc_proto)) = proto_of_global(vm, host, "Document") {
        install_accessor(
            vm,
            host,
            doc_proto,
            "onselectionchange",
            Some(document_onselectionchange_get),
            Some(document_onselectionchange_set),
        );
    }
    crate::register_late_install(install_selection_patch);
}
