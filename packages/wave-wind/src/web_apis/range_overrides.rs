// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CharacterData and node text overrides plus the `Range` prototype installer.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{NativeFnPtr, Vm, get_own_property_desc};

use crate::state::{
    WaveWindState, install_accessor, install_ctor, install_data, install_method, make_dom_rect,
    make_proto, type_error, with_state, with_state_mut,
};
use crate::traits::{WaveGeometry, WaveNode};

use super::dom_exception::throw_dom_exception;
use super::helpers::{
    arg, define_hidden, get_hidden, get_prop_named, illegal_constructor, install_symbol_data,
    new_object_with_proto, node_child_index, proto_of_global, registry_set, str_value,
    value_to_number, wrap_node_value,
};
use super::event_overrides::call_original_method;
use super::range::{
    RangeNode, is_char_data_type, light_parent_node, range_live_split_text,
    range_node_length_light, range_node_type, unwrap_range_node, webidl_unsigned_long,
};
use super::range_ops::{
    range_clone_range, range_collapse, range_collapsed_getter, range_common_ancestor_getter,
    range_ctor, range_end_container_getter, range_end_container_setter, range_end_offset_getter,
    range_end_offset_setter, range_select_node, range_select_node_contents, range_set_end,
    range_set_end_after, range_set_end_before, range_set_start, range_set_start_after,
    range_set_start_before, range_start_container_getter, range_start_container_setter,
    range_start_offset_getter, range_start_offset_setter,
};
use super::range_clone::{
    range_clone_contents, range_delete_contents, range_extract_contents, range_live_replace_data,
    range_to_string,
};
use super::range_mutate::{
    range_compare_boundary_points, range_compare_point, range_create_contextual_fragment,
    range_detach, range_get_bounding_client_rect, range_get_client_rects, range_insert_node,
    range_intersects_node, range_is_point_in_range, range_surround_contents,
};

pub(super) fn range_char_data_this(vm: &Vm, this: Value) -> Option<NodeId> {
    let node = WaveWindState::unwrap_node(vm, this)?;
    let ty = with_state(|s| s.page.node_type(node));
    is_char_data_type(ty).then_some(node)
}

pub(super) fn range_node_len_now(node: NodeId) -> usize {
    with_state(|s| range_node_length_light(&s.page, node))
}

pub(super) fn char_data_get_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    call_original_method(vm, host, this, args, "origCharDataGet")
}

pub(super) fn char_data_set_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let result = call_original_method(vm, host, this, args, "origCharDataSet")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        range_live_replace_data(vm, host, node, 0, old_len, new_len);
    }
    Ok(result)
}

pub(super) fn node_text_content_get_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    call_original_method(vm, host, this, args, "origNodeTextContentGet")
}

pub(super) fn node_text_content_set_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let result = call_original_method(vm, host, this, args, "origNodeTextContentSet")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        range_live_replace_data(vm, host, node, 0, old_len, new_len);
    }
    Ok(result)
}

pub(super) fn node_node_value_get_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    call_original_method(vm, host, this, args, "origNodeValueGet")
}

pub(super) fn node_node_value_set_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let result = call_original_method(vm, host, this, args, "origNodeValueSet")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        range_live_replace_data(vm, host, node, 0, old_len, new_len);
    }
    Ok(result)
}

pub(super) fn char_data_append_data_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let result = call_original_method(vm, host, this, args, "origCharAppendData")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        let added = new_len.saturating_sub(old_len);
        range_live_replace_data(vm, host, node, old_len, 0, added);
    }
    Ok(result)
}

pub(super) fn char_data_insert_data_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let offset_num = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    let offset = webidl_unsigned_long(offset_num) as usize;
    let result = call_original_method(vm, host, this, args, "origCharInsertData")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        let added = new_len.saturating_sub(old_len);
        range_live_replace_data(vm, host, node, offset, 0, added);
    }
    Ok(result)
}

pub(super) fn char_data_delete_data_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let offset_num = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    let count_num = value_to_number(vm, host, arg(args, 1)).unwrap_or(0.0);
    let offset = webidl_unsigned_long(offset_num) as usize;
    let count = webidl_unsigned_long(count_num) as usize;
    let result = call_original_method(vm, host, this, args, "origCharDeleteData")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let clamped = count.min(old_len.saturating_sub(offset));
        range_live_replace_data(vm, host, node, offset, clamped, 0);
    }
    Ok(result)
}

pub(super) fn char_data_replace_data_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = range_char_data_this(vm, this);
    let old_len = node.map(range_node_len_now);
    let offset_num = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    let count_num = value_to_number(vm, host, arg(args, 1)).unwrap_or(0.0);
    let offset = webidl_unsigned_long(offset_num) as usize;
    let count = webidl_unsigned_long(count_num) as usize;
    let result = call_original_method(vm, host, this, args, "origCharReplaceData")?;
    if let (Some(node), Some(old_len)) = (node, old_len) {
        let new_len = range_node_len_now(node);
        let clamped = count.min(old_len.saturating_sub(offset));
        let replacement_len = new_len.saturating_add(clamped).saturating_sub(old_len);
        range_live_replace_data(vm, host, node, offset, clamped, replacement_len);
    }
    Ok(result)
}

pub(super) fn char_data_split_text_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).filter(|&n| with_state(|s| s.page.node_type(n) == 3));
    let old_len = node.map(range_node_len_now);
    let parent_info = node.and_then(|n| {
        with_state(|s| {
            let parent = light_parent_node(&s.page, n)?;
            let index = node_child_index(&s.page, parent, n);
            Some((parent, index))
        })
    });
    let result = call_original_method(vm, host, this, args, "origCharSplitText")?;
    if let (Some(old_node), Some(old_len)) = (node, old_len)
        && let Some(new_node) = WaveWindState::unwrap_node(vm, result)
    {
        let offset = range_node_len_now(old_node);
        range_live_split_text(vm, host, old_node, old_len, offset, parent_info, new_node);
    }
    Ok(result)
}

pub(super) fn install_character_data_range_overrides(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if let Some(character_data) = proto_of_global(vm, host, "CharacterData").ok().flatten() {
        let key = str_value(vm, "data");
        if let Ok(Some(desc)) =
            get_own_property_desc(vm, host, Value::from_object(character_data), key)
            && let (Some(getter), Some(setter)) = (desc.get, desc.set)
        {
            let _ = registry_set(vm, host, "origCharDataGet", getter);
            let _ = registry_set(vm, host, "origCharDataSet", setter);
            install_accessor(
                vm,
                host,
                character_data,
                "data",
                Some(char_data_get_override),
                Some(char_data_set_override),
            );
        }
        for (orig_key, name, wrapper) in [
            (
                "origCharAppendData",
                "appendData",
                char_data_append_data_override as NativeFnPtr,
            ),
            (
                "origCharInsertData",
                "insertData",
                char_data_insert_data_override as NativeFnPtr,
            ),
            (
                "origCharDeleteData",
                "deleteData",
                char_data_delete_data_override as NativeFnPtr,
            ),
            (
                "origCharReplaceData",
                "replaceData",
                char_data_replace_data_override as NativeFnPtr,
            ),
            (
                "origCharSplitText",
                "splitText",
                char_data_split_text_override as NativeFnPtr,
            ),
        ] {
            if let Ok(original) = get_prop_named(vm, host, Value::from_object(character_data), name)
            {
                let _ = registry_set(vm, host, orig_key, original);
                install_method(vm, host, character_data, name, wrapper);
            }
        }
    }
    if let Some(node_proto) = proto_of_global(vm, host, "Node").ok().flatten() {
        for (name, get_key, set_key, get_wrapper, set_wrapper) in [
            (
                "textContent",
                "origNodeTextContentGet",
                "origNodeTextContentSet",
                node_text_content_get_override as NativeFnPtr,
                node_text_content_set_override as NativeFnPtr,
            ),
            (
                "nodeValue",
                "origNodeValueGet",
                "origNodeValueSet",
                node_node_value_get_override as NativeFnPtr,
                node_node_value_set_override as NativeFnPtr,
            ),
        ] {
            let key = str_value(vm, name);
            if let Ok(Some(desc)) =
                get_own_property_desc(vm, host, Value::from_object(node_proto), key)
                && let (Some(getter), Some(setter)) = (desc.get, desc.set)
            {
                let _ = registry_set(vm, host, get_key, getter);
                let _ = registry_set(vm, host, set_key, setter);
                install_accessor(
                    vm,
                    host,
                    node_proto,
                    name,
                    Some(get_wrapper),
                    Some(set_wrapper),
                );
            }
        }
    }
}

fn static_range_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let init = arg(args, 0);
    if !init.is_object() {
        return Err(type_error("StaticRange: argument must be a dictionary"));
    }
    let sc_val = get_prop_named(vm, host, init, "startContainer")?;
    let so_val = get_prop_named(vm, host, init, "startOffset")?;
    let ec_val = get_prop_named(vm, host, init, "endContainer")?;
    let eo_val = get_prop_named(vm, host, init, "endOffset")?;
    if sc_val.is_undefined()
        || so_val.is_undefined()
        || ec_val.is_undefined()
        || eo_val.is_undefined()
    {
        return Err(type_error(
            "Failed to construct 'StaticRange': required member missing",
        ));
    }
    let sc = unwrap_range_node(vm, host, sc_val)?;
    let ec = unwrap_range_node(vm, host, ec_val)?;
    for node in [sc, ec] {
        if matches!(node, RangeNode::Attr(_)) {
            return Err(throw_dom_exception(
                vm,
                host,
                "InvalidNodeTypeError",
                "Failed to construct 'StaticRange': Attr nodes are not allowed.",
            ));
        }
        if range_node_type(vm, host, node) == 10 {
            return Err(throw_dom_exception(
                vm,
                host,
                "InvalidNodeTypeError",
                "Failed to construct 'StaticRange': doctype is not valid.",
            ));
        }
    }
    let start_offset = webidl_unsigned_long(value_to_number(vm, host, so_val).unwrap_or(0.0));
    let end_offset = webidl_unsigned_long(value_to_number(vm, host, eo_val).unwrap_or(0.0));
    let proto = proto_of_global(vm, host, "StaticRange")?;
    let obj = new_object_with_proto(vm, proto);
    let sc_hidden = match sc {
        RangeNode::Node(n) => Value::from_u32(n.raw()),
        RangeNode::Attr(id) => Value::from_object(id),
    };
    let ec_hidden = match ec {
        RangeNode::Node(n) => Value::from_u32(n.raw()),
        RangeNode::Attr(id) => Value::from_object(id),
    };
    define_hidden(vm, host, obj, "__ks_start_container", sc_hidden);
    define_hidden(
        vm,
        host,
        obj,
        "__ks_start_offset",
        Value::from_u32(start_offset),
    );
    define_hidden(vm, host, obj, "__ks_end_container", ec_hidden);
    define_hidden(
        vm,
        host,
        obj,
        "__ks_end_offset",
        Value::from_u32(end_offset),
    );
    Ok(Value::from_object(obj))
}

fn caret_hidden_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: wind::value::ObjectId,
) -> Result<Value, JsError> {
    for key in [
        "__ks_offset_node",
        "__ks_caret_node",
        "__ks_caret_offset_node",
    ] {
        let value = get_hidden(vm, host, obj, key)?;
        if !value.is_undefined() {
            return Ok(value);
        }
    }
    Ok(Value::UNDEFINED)
}

fn caret_offset_node_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let value = caret_hidden_node(vm, host, obj)?;
    if value.is_undefined() {
        return Err(type_error("Illegal invocation"));
    }
    if value.is_object() {
        return Ok(value);
    }
    let raw = value
        .as_i32()
        .map(|n| n as u32)
        .or_else(|| value.as_f64().map(|n| n as u32));
    Ok(raw
        .and_then(NodeId::from_raw)
        .map(|node| wrap_node_value(vm, node))
        .unwrap_or(Value::NULL))
}

fn caret_offset_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let mut value = get_hidden(vm, host, obj, "__ks_offset")?;
    if value.is_undefined() {
        value = get_hidden(vm, host, obj, "__ks_caret_offset")?;
    }
    if value.is_undefined() {
        return Err(type_error("Illegal invocation"));
    }
    Ok(value)
}

fn caret_get_client_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rect = get_hidden(vm, host, obj, "__ks_caret_rect")?;
    if rect.is_object() {
        return Ok(rect);
    }
    let value = caret_hidden_node(vm, host, obj)?;
    if value.is_undefined() {
        return Err(type_error("Illegal invocation"));
    }
    let node = if value.is_object() {
        WaveWindState::unwrap_node(vm, value)
    } else {
        value
            .as_i32()
            .map(|n| n as u32)
            .or_else(|| value.as_f64().map(|n| n as u32))
            .and_then(NodeId::from_raw)
    };
    let (x, y, w, h) = match node {
        Some(node) => {
            let rect = with_state_mut(|s| s.page.bounding_client_rect(node));
            (
                f64::from(rect.x),
                f64::from(rect.y),
                f64::from(rect.width),
                f64::from(rect.height),
            )
        }
        None => (0.0, 0.0, 0.0, 0.0),
    };
    Ok(make_dom_rect(vm, host, x, y, w, h))
}

pub(super) fn install_range(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let abstract_proto = make_proto(vm, None);
    install_ctor(
        vm,
        host,
        "AbstractRange",
        abstract_proto,
        illegal_constructor,
    );
    let abstract_tag = str_value(vm, "AbstractRange");
    install_symbol_data(vm, host, abstract_proto, "toStringTag", abstract_tag);
    install_accessor(
        vm,
        host,
        abstract_proto,
        "startContainer",
        Some(range_start_container_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        abstract_proto,
        "startOffset",
        Some(range_start_offset_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        abstract_proto,
        "endContainer",
        Some(range_end_container_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        abstract_proto,
        "endOffset",
        Some(range_end_offset_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        abstract_proto,
        "collapsed",
        Some(range_collapsed_getter),
        None,
    );
    let static_proto = make_proto(vm, Some(abstract_proto));
    let static_tag = str_value(vm, "StaticRange");
    install_symbol_data(vm, host, static_proto, "toStringTag", static_tag);
    install_ctor(vm, host, "StaticRange", static_proto, static_range_ctor);
    let caret_proto = make_proto(vm, None);
    let caret_tag = str_value(vm, "CaretPosition");
    install_symbol_data(vm, host, caret_proto, "toStringTag", caret_tag);
    install_ctor(vm, host, "CaretPosition", caret_proto, illegal_constructor);
    install_accessor(
        vm,
        host,
        caret_proto,
        "offsetNode",
        Some(caret_offset_node_get),
        None,
    );
    install_accessor(
        vm,
        host,
        caret_proto,
        "offset",
        Some(caret_offset_get),
        None,
    );
    install_method(
        vm,
        host,
        caret_proto,
        "getClientRect",
        caret_get_client_rect,
    );
    let proto = make_proto(vm, Some(abstract_proto));
    with_state_mut(|s| s.protos.range = Some(proto));
    let ctor = install_ctor(vm, host, "Range", proto, range_ctor);
    let tag = str_value(vm, "Range");
    install_symbol_data(vm, host, proto, "toStringTag", tag);
    install_accessor(
        vm,
        host,
        proto,
        "startContainer",
        Some(range_start_container_getter),
        Some(range_start_container_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "startOffset",
        Some(range_start_offset_getter),
        Some(range_start_offset_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "endContainer",
        Some(range_end_container_getter),
        Some(range_end_container_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "endOffset",
        Some(range_end_offset_getter),
        Some(range_end_offset_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "collapsed",
        Some(range_collapsed_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "commonAncestorContainer",
        Some(range_common_ancestor_getter),
        None,
    );
    install_method(vm, host, proto, "setStart", range_set_start);
    install_method(vm, host, proto, "setEnd", range_set_end);
    install_method(vm, host, proto, "setStartBefore", range_set_start_before);
    install_method(vm, host, proto, "setStartAfter", range_set_start_after);
    install_method(vm, host, proto, "setEndBefore", range_set_end_before);
    install_method(vm, host, proto, "setEndAfter", range_set_end_after);
    install_method(vm, host, proto, "selectNode", range_select_node);
    install_method(
        vm,
        host,
        proto,
        "selectNodeContents",
        range_select_node_contents,
    );
    install_method(vm, host, proto, "collapse", range_collapse);
    install_method(vm, host, proto, "cloneRange", range_clone_range);
    install_method(vm, host, proto, "toString", range_to_string);
    install_method(vm, host, proto, "cloneContents", range_clone_contents);
    install_method(vm, host, proto, "extractContents", range_extract_contents);
    install_method(vm, host, proto, "deleteContents", range_delete_contents);
    install_method(vm, host, proto, "insertNode", range_insert_node);
    install_method(vm, host, proto, "surroundContents", range_surround_contents);
    install_method(vm, host, proto, "detach", range_detach);
    install_method(
        vm,
        host,
        proto,
        "createContextualFragment",
        range_create_contextual_fragment,
    );
    install_method(
        vm,
        host,
        proto,
        "compareBoundaryPoints",
        range_compare_boundary_points,
    );
    install_method(vm, host, proto, "comparePoint", range_compare_point);
    install_method(vm, host, proto, "isPointInRange", range_is_point_in_range);
    install_method(vm, host, proto, "intersectsNode", range_intersects_node);
    install_method(
        vm,
        host,
        proto,
        "getBoundingClientRect",
        range_get_bounding_client_rect,
    );
    install_method(vm, host, proto, "getClientRects", range_get_client_rects);
    for (name, value) in [
        ("START_TO_START", 0),
        ("START_TO_END", 1),
        ("END_TO_END", 2),
        ("END_TO_START", 3),
    ] {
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
    install_character_data_range_overrides(vm, host);
}
