// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Range` constructor, boundary setters, selection helpers and cloning.

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{type_error, with_state, with_state_mut};
use crate::traits::{WaveElement, WaveNode};

use super::helpers::{
    arg, arg_string, bool_val, get_hidden_usize, node_child_index, set_hidden, this_obj, to_bool,
    wrap_node_value,
};
use super::range::{
    RangeNode, create_range_impl, get_hidden_range_node, light_root_node, range_arg_offset,
    range_bounds, range_common_ancestor_light, range_compare_points, range_node_length,
    range_node_type, range_node_value, range_nodes_same_root, range_set_boundary,
    set_hidden_range_node, unwrap_range_node,
};
use super::dom_exception::throw_dom_exception;

pub(super) fn range_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_object(create_range_impl(vm, host)?))
}

pub(super) fn range_start_container_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_range_node(vm, host, obj, "__ks_start_container")?;
    Ok(range_node_value(vm, node))
}

pub(super) fn range_start_offset_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    Ok(Value::from_u32(
        get_hidden_usize(vm, host, obj, "__ks_start_offset")? as u32,
    ))
}

pub(super) fn range_end_container_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_range_node(vm, host, obj, "__ks_end_container")?;
    Ok(range_node_value(vm, node))
}

pub(super) fn range_end_offset_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    Ok(Value::from_u32(
        get_hidden_usize(vm, host, obj, "__ks_end_offset")? as u32,
    ))
}

pub(super) fn range_start_container_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let (_, _, ec, eo) = range_bounds(vm, host, obj)?;
    let so = get_hidden_usize(vm, host, obj, "__ks_start_offset")?;
    if !range_nodes_same_root(vm, host, node, ec)
        || range_compare_points(vm, host, node, so, ec, eo) > 0
    {
        set_hidden_range_node(vm, host, obj, "__ks_end_container", node)?;
        set_hidden(vm, host, obj, "__ks_end_offset", Value::from_u32(so as u32))?;
    }
    set_hidden_range_node(vm, host, obj, "__ks_start_container", node)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn range_start_offset_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let offset = range_arg_offset(vm, host, args, 0);
    let (sc, _, ec, eo) = range_bounds(vm, host, obj)?;
    if !range_nodes_same_root(vm, host, sc, ec)
        || range_compare_points(vm, host, sc, offset, ec, eo) > 0
    {
        set_hidden(
            vm,
            host,
            obj,
            "__ks_end_offset",
            Value::from_u32(offset as u32),
        )?;
    }
    set_hidden(
        vm,
        host,
        obj,
        "__ks_start_offset",
        Value::from_u32(offset as u32),
    )?;
    Ok(Value::UNDEFINED)
}

pub(super) fn range_end_container_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let (sc, so, _, _) = range_bounds(vm, host, obj)?;
    let eo = get_hidden_usize(vm, host, obj, "__ks_end_offset")?;
    if !range_nodes_same_root(vm, host, sc, node)
        || range_compare_points(vm, host, node, eo, sc, so) < 0
    {
        set_hidden_range_node(vm, host, obj, "__ks_start_container", node)?;
        set_hidden(
            vm,
            host,
            obj,
            "__ks_start_offset",
            Value::from_u32(eo as u32),
        )?;
    }
    set_hidden_range_node(vm, host, obj, "__ks_end_container", node)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn range_end_offset_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let offset = range_arg_offset(vm, host, args, 0);
    let (sc, so, ec, _) = range_bounds(vm, host, obj)?;
    if !range_nodes_same_root(vm, host, sc, ec)
        || range_compare_points(vm, host, ec, offset, sc, so) < 0
    {
        set_hidden(
            vm,
            host,
            obj,
            "__ks_start_offset",
            Value::from_u32(offset as u32),
        )?;
    }
    set_hidden(
        vm,
        host,
        obj,
        "__ks_end_offset",
        Value::from_u32(offset as u32),
    )?;
    Ok(Value::UNDEFINED)
}

pub(super) fn range_collapsed_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    Ok(bool_val(sc == ec && so == eo))
}

pub(super) fn common_ancestor_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<RangeNode, JsError> {
    let (sc, _, ec, _) = range_bounds(vm, host, obj)?;
    let result = match (sc, ec) {
        (RangeNode::Attr(a), RangeNode::Attr(_)) => RangeNode::Attr(a),
        (RangeNode::Node(sn), RangeNode::Node(en)) => {
            with_state(|s| match range_common_ancestor_light(&s.page, sn, en) {
                Some(n) => RangeNode::Node(n),
                None => RangeNode::Node(light_root_node(&s.page, sn)),
            })
        }
        (node, _) => node,
    };
    Ok(result)
}

pub(super) fn range_common_ancestor_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = common_ancestor_node(vm, host, obj)?;
    Ok(range_node_value(vm, node))
}

pub(super) fn range_set_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let offset = range_arg_offset(vm, host, args, 1);
    range_set_boundary(vm, host, obj, node, offset, true)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn range_set_end(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let offset = range_arg_offset(vm, host, args, 1);
    range_set_boundary(vm, host, obj, node, offset, false)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn range_boundary_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    args: &[Value],
    is_start: bool,
    after: bool,
) -> Result<Value, JsError> {
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let RangeNode::Node(n) = node else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Node has no parent.",
        ));
    };
    let parent = with_state(|s| s.page.parent_node(n));
    let Some(parent) = parent else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Node has no parent.",
        ));
    };
    let index = with_state(|s| node_child_index(&s.page, parent, n));
    let offset = if after { index + 1 } else { index };
    range_set_boundary(vm, host, obj, RangeNode::Node(parent), offset, is_start)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn range_set_start_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    range_boundary_before(vm, host, obj, args, true, false)
}

pub(super) fn range_set_start_after(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    range_boundary_before(vm, host, obj, args, true, true)
}

pub(super) fn range_set_end_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    range_boundary_before(vm, host, obj, args, false, false)
}

pub(super) fn range_set_end_after(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    range_boundary_before(vm, host, obj, args, false, true)
}

pub(super) fn range_select_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let RangeNode::Node(n) = node else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Node has no parent.",
        ));
    };
    let parent = with_state(|s| s.page.parent_node(n));
    let Some(parent) = parent else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Node has no parent.",
        ));
    };
    let index = with_state(|s| node_child_index(&s.page, parent, n));
    let parent_node = RangeNode::Node(parent);
    set_hidden_range_node(vm, host, obj, "__ks_start_container", parent_node)?;
    set_hidden(
        vm,
        host,
        obj,
        "__ks_start_offset",
        Value::from_u32(index as u32),
    )?;
    set_hidden_range_node(vm, host, obj, "__ks_end_container", parent_node)?;
    set_hidden(
        vm,
        host,
        obj,
        "__ks_end_offset",
        Value::from_u32((index + 1) as u32),
    )?;
    Ok(Value::UNDEFINED)
}

pub(super) fn range_select_node_contents(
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
            "Cannot select the contents of a doctype.",
        ));
    }
    let end = range_node_length(vm, host, node)?;
    set_hidden_range_node(vm, host, obj, "__ks_start_container", node)?;
    set_hidden(vm, host, obj, "__ks_start_offset", Value::from_i32(0))?;
    set_hidden_range_node(vm, host, obj, "__ks_end_container", node)?;
    set_hidden(
        vm,
        host,
        obj,
        "__ks_end_offset",
        Value::from_u32(end as u32),
    )?;
    Ok(Value::UNDEFINED)
}

pub(super) fn range_collapse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let to_start = if arg(args, 0).is_undefined() {
        false
    } else {
        to_bool(vm, arg(args, 0))
    };
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if to_start {
        set_hidden_range_node(vm, host, obj, "__ks_end_container", sc)?;
        set_hidden(vm, host, obj, "__ks_end_offset", Value::from_u32(so as u32))?;
    } else {
        set_hidden_range_node(vm, host, obj, "__ks_start_container", ec)?;
        set_hidden(
            vm,
            host,
            obj,
            "__ks_start_offset",
            Value::from_u32(eo as u32),
        )?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn range_clone_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let clone = create_range_impl(vm, host)?;
    set_hidden_range_node(vm, host, clone, "__ks_start_container", sc)?;
    set_hidden(
        vm,
        host,
        clone,
        "__ks_start_offset",
        Value::from_u32(so as u32),
    )?;
    set_hidden_range_node(vm, host, clone, "__ks_end_container", ec)?;
    set_hidden(
        vm,
        host,
        clone,
        "__ks_end_offset",
        Value::from_u32(eo as u32),
    )?;
    Ok(Value::from_object(clone))
}

pub(super) fn range_create_contextual_fragment(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let range = this_obj(this)?;
    if args.is_empty() {
        return Err(type_error("createContextualFragment requires an argument"));
    }
    let html = arg_string(vm, host, args, 0)?;
    let (sc, _, _, _) = range_bounds(vm, host, range)?;
    let context = match sc {
        RangeNode::Node(node) => with_state(|s| {
            if s.page.node_type(node) == 1 {
                Some(node)
            } else {
                s.page
                    .parent_node(node)
                    .filter(|&parent| s.page.node_type(parent) == 1)
            }
        }),
        RangeNode::Attr(_) => None,
    };
    let frag = with_state_mut(|s| {
        let (local, ns) = match context {
            Some(node) => {
                let ns = s.page.namespace(node).unwrap_or(NamespaceId::Html);
                let mut local = s
                    .page
                    .local_name(node)
                    .cloned()
                    .unwrap_or_else(|| LocalName::from("body"));
                let local_text: &str = local.as_ref();
                if local_text == "html"
                    && ns.is_html()
                    && !super::dom_parser::node_is_xml_document(&s.page, node)
                {
                    local = LocalName::from("body");
                }
                (local, ns)
            }
            None => (LocalName::from("body"), NamespaceId::Html),
        };
        let frag = s.page.doc.parse_fragment(&html, local, ns, false);
        s.page.fragments.insert(frag);
        frag
    });
    Ok(wrap_node_value(vm, frag))
}
