// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Range` insertion, surrounding, contextual fragments, comparison and geometry.

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use crate::state::{
    WaveWindState, make_dom_rect, make_js_array, type_error, with_state, with_state_mut,
};
use crate::traits::{WaveGeometry, WaveNode};

use super::helpers::{
    arg, arg_string, bool_val, node_child_index, this_obj, value_to_number, wrap_node_value,
};
use super::range::{
    RangeNode, light_parent_node, range_arg_offset, range_bounds, range_common_ancestor_light,
    range_compare_points, range_node_index, range_node_length, range_node_parent, range_node_type,
    range_nodes_same_root, unwrap_range_node, webidl_unsigned_short,
};
use super::range_ops::range_select_node;
use super::range_clone::range_extract_contents;
use super::dom_exception::throw_dom_exception;

pub(super) fn range_insert_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let new_node = unwrap_range_node(vm, host, arg(args, 0))?;
    let (sc, so, _, _) = range_bounds(vm, host, obj)?;
    let RangeNode::Node(sc_node) = sc else {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Cannot insert into an Attr node.",
        ));
    };
    let new_id = match new_node {
        RangeNode::Node(n) => {
            let ty = with_state(|s| s.page.node_type(n));
            if matches!(ty, 9 | 10) {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "HierarchyRequestError",
                    "Cannot insert this node.",
                ));
            }
            n
        }
        RangeNode::Attr(_) => {
            return Err(throw_dom_exception(
                vm,
                host,
                "HierarchyRequestError",
                "Cannot insert an Attr node.",
            ));
        }
    };
    if sc_node == new_id {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Cannot insert a node into itself.",
        ));
    }
    let sc_type = with_state(|s| s.page.node_type(sc_node));
    if matches!(sc_type, 7 | 8 | 10) {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Range start node cannot contain inserted nodes.",
        ));
    }
    if sc_type == 3 && with_state(|s| s.page.parent_node(sc_node).is_none()) {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Range start text node has no parent.",
        ));
    }
    with_state_mut(|s| {
        if s.page.node_type(sc_node) == 3 {
            if let Some(parent) = s.page.parent_node(sc_node) {
                let idx = node_child_index(&s.page, parent, sc_node);
                let reference = s.page.child_nodes(parent).get(idx + 1).copied();
                let _ = s.page.insert_before(parent, new_id, reference);
            }
        } else {
            let kids = s.page.child_nodes(sc_node);
            let reference = kids.get(so).copied();
            let _ = s.page.insert_before(sc_node, new_id, reference);
        }
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn range_surround_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let new_parent = unwrap_range_node(vm, host, arg(args, 0))?;
    let new_id = match new_parent {
        RangeNode::Attr(_) => {
            return Err(throw_dom_exception(
                vm,
                host,
                "InvalidNodeTypeError",
                "Cannot surround contents with an Attr node.",
            ));
        }
        RangeNode::Node(n) => {
            let ty = with_state(|s| s.page.node_type(n));
            if matches!(ty, 9..=11) {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "InvalidNodeTypeError",
                    "Cannot surround contents with this node type.",
                ));
            }
            n
        }
    };
    let (sc, _, ec, _) = range_bounds(vm, host, obj)?;
    if matches!(sc, RangeNode::Attr(_)) || matches!(ec, RangeNode::Attr(_)) {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Cannot insert into an Attr node.",
        ));
    }
    if let (RangeNode::Node(sn), RangeNode::Node(en)) = (sc, ec)
        && with_state(|s| {
            let page = &s.page;
            let Some(common) = range_common_ancestor_light(page, sn, en) else {
                return false;
            };
            for start in [sn, en] {
                let mut cur = Some(start);
                while let Some(n) = cur {
                    if n == common {
                        break;
                    }
                    if page.node_type(n) != 3 {
                        return true;
                    }
                    cur = light_parent_node(page, n);
                }
            }
            false
        })
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "A non-Text node is partially contained in the range.",
        ));
    }
    let frag_val = range_extract_contents(vm, host, this, args)?;
    let kids = with_state(|s| s.page.child_nodes(new_id));
    for k in kids {
        let _ = with_state_mut(|s| s.page.remove_child(new_id, k));
    }
    let np_val = wrap_node_value(vm, new_id);
    range_insert_node(vm, host, this, &[np_val])?;
    if let Some(frag_node) = WaveWindState::unwrap_node(vm, frag_val) {
        let frag_kids = with_state(|s| s.page.child_nodes(frag_node));
        for k in frag_kids {
            let _ = with_state_mut(|s| s.page.remove_child(frag_node, k));
            let _ = with_state_mut(|s| s.page.append_child(new_id, k));
        }
    }
    let np_val = wrap_node_value(vm, new_id);
    range_select_node(vm, host, this, &[np_val])?;
    Ok(Value::UNDEFINED)
}

pub(super) fn range_create_contextual_fragment(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let html = arg_string(vm, host, args, 0)?;
    let frag = with_state_mut(|s| {
        s.page
            .doc
            .parse_fragment(&html, LocalName::from("body"), NamespaceId::Html, false)
    });
    Ok(wrap_node_value(vm, frag))
}

pub(super) fn range_compare_boundary_points(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let how_num = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    let how = webidl_unsigned_short(how_num);
    if how > 3 {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "Invalid comparison method.",
        ));
    }
    let other = arg(args, 1)
        .as_object()
        .ok_or_else(|| type_error("Parameter is not a Range"))?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let (osc, oso, oec, oeo) = range_bounds(vm, host, other)?;
    if !range_nodes_same_root(vm, host, sc, osc) {
        return Err(throw_dom_exception(
            vm,
            host,
            "WrongDocumentError",
            "The two ranges are not in the same tree.",
        ));
    }
    let (a_node, a_off, b_node, b_off) = match how {
        0 => (sc, so, osc, oso),
        1 => (ec, eo, osc, oso),
        2 => (ec, eo, oec, oeo),
        _ => (sc, so, oec, oeo),
    };
    let cmp = range_compare_points(vm, host, a_node, a_off, b_node, b_off);
    Ok(Value::from_i32(cmp))
}

pub(super) fn range_compare_point(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let offset = range_arg_offset(vm, host, args, 1);
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if !range_nodes_same_root(vm, host, sc, node) {
        return Err(throw_dom_exception(
            vm,
            host,
            "WrongDocumentError",
            "The point is not in the same tree as the range.",
        ));
    }
    if range_node_type(vm, host, node) == 10 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Range boundary point cannot be a doctype.",
        ));
    }
    let len = range_node_length(vm, host, node)?;
    if offset > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Offset exceeds node length.",
        ));
    }
    let cmp = if range_compare_points(vm, host, node, offset, sc, so) < 0 {
        -1
    } else if range_compare_points(vm, host, node, offset, ec, eo) > 0 {
        1
    } else {
        0
    };
    Ok(Value::from_i32(cmp))
}

pub(super) fn range_is_point_in_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let offset = range_arg_offset(vm, host, args, 1);
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if !range_nodes_same_root(vm, host, sc, node) {
        return Ok(Value::FALSE);
    }
    if range_node_type(vm, host, node) == 10 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Range boundary point cannot be a doctype.",
        ));
    }
    let len = range_node_length(vm, host, node)?;
    if offset > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Offset exceeds node length.",
        ));
    }
    let inside = range_compare_points(vm, host, node, offset, sc, so) >= 0
        && range_compare_points(vm, host, node, offset, ec, eo) <= 0;
    Ok(bool_val(inside))
}

pub(super) fn range_intersects_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_range_node(vm, host, arg(args, 0))?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if !range_nodes_same_root(vm, host, sc, node) {
        return Ok(Value::FALSE);
    }
    let Some(parent) = range_node_parent(vm, host, node) else {
        return Ok(Value::TRUE);
    };
    let offset = range_node_index(vm, host, node);
    let before_end = range_compare_points(vm, host, parent, offset, ec, eo) < 0;
    let after_start = range_compare_points(vm, host, parent, offset + 1, sc, so) > 0;
    Ok(bool_val(before_end && after_start))
}

pub(super) fn range_get_bounding_client_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let (x, y, w, h) = match (sc, ec) {
        (RangeNode::Node(sn), RangeNode::Node(en)) if !(sc == ec && so == eo) => {
            let rect = with_state_mut(|s| s.page.bounding_client_rect(sn));
            let _ = en;
            (
                f64::from(rect.x),
                f64::from(rect.y),
                f64::from(rect.width),
                f64::from(rect.height),
            )
        }
        _ => (0.0, 0.0, 0.0, 0.0),
    };
    Ok(make_dom_rect(vm, host, x, y, w, h))
}

pub(super) fn range_get_client_rects(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let rect = range_get_bounding_client_rect(vm, host, this, args)?;
    let _ = rect;
    Ok(make_js_array(vm, host, &[], None))
}

pub(super) fn range_detach(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}
