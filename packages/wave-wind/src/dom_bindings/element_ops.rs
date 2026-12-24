// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element selectors, DOM mutation, adjacent insertion, geometry and scrolling.

use wave_dom::{NodeId, NodeKind};
use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, make_dom_rect, make_js_array, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement, WaveGeometry};

use super::collections::{collection_by_class_name, collection_by_tag_name, collection_by_tag_name_ns};
use super::helpers::{
    arg, arg_f64, arg_i32, arg_str, f64_of, first_child_of, get_internal, get_prop, is_fragment,
    node_kind, node_list_value, opt_str, parent_of, set_internal, this_node, wrap_opt,
};
use super::mutation::{
    RelativeInsert, args_to_nodes, dom_insert_before, dom_remove_child, insert_relative,
    parse_html_fragment_nodes, remove_all_children, viable_next_sibling,
};

pub(super) fn element_scroll_metrics(
    _vm: &mut Vm,
    node: NodeId,
) -> Option<wave_layout::query::ScrollMetrics> {
    with_state_mut(|s| s.page.scroll_metrics(node))
}

pub(super) fn element_bounding_rect(_vm: &mut Vm, node: NodeId) -> (f32, f32, f32, f32) {
    let rect = with_state_mut(|s| s.page.bounding_client_rect(node));
    (rect.x, rect.y, rect.width, rect.height)
}

pub(super) fn element_client_width(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = if let Some(m) = element_scroll_metrics(vm, node) {
        m.client_width
    } else {
        element_bounding_rect(vm, node).2
    };
    Ok(Value::from_number(f64::from(value)))
}

pub(super) fn element_client_height(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = if let Some(m) = element_scroll_metrics(vm, node) {
        m.client_height
    } else {
        element_bounding_rect(vm, node).3
    };
    Ok(Value::from_number(f64::from(value)))
}

pub(super) fn element_client_top(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(0.0))
}

pub(super) fn element_client_left(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(0.0))
}

pub(super) fn element_scroll_width(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = if let Some(m) = element_scroll_metrics(vm, node) {
        m.scroll_width.max(m.client_width)
    } else {
        element_bounding_rect(vm, node).2
    };
    Ok(Value::from_number(f64::from(value)))
}

pub(super) fn element_scroll_height(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = if let Some(m) = element_scroll_metrics(vm, node) {
        m.scroll_height.max(m.client_height)
    } else {
        element_bounding_rect(vm, node).3
    };
    Ok(Value::from_number(f64::from(value)))
}

pub(super) fn element_scroll_top_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(v) = get_internal(vm, host, this, "__ks_scroll_top") {
        return Ok(v);
    }
    let node = this_node(vm, this)?;
    if matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node) {
        let y = with_state(|s| s.scroll_y);
        return Ok(Value::from_number(y));
    }
    let y = element_scroll_metrics(vm, node)
        .map(|m| m.scroll_top)
        .unwrap_or(0.0);
    Ok(Value::from_number(f64::from(y)))
}

pub(super) fn element_scroll_top_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_f64(vm, host, args, 0).max(0.0);
    let node = this_node(vm, this)?;
    if matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node) {
        let x = with_state(|s| s.scroll_x);
        with_state_mut(|s| {
            s.scroll_y = value;
            s.page.layout.set_page_scroll(x as f32, value as f32);
            s.page.mark_mutated();
        });
    } else {
        set_internal(vm, host, this, "__ks_scroll_top", Value::from_number(value));
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn element_scroll_left_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(v) = get_internal(vm, host, this, "__ks_scroll_left") {
        return Ok(v);
    }
    let node = this_node(vm, this)?;
    if matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node) {
        let x = with_state(|s| s.scroll_x);
        return Ok(Value::from_number(x));
    }
    let x = element_scroll_metrics(vm, node)
        .map(|m| m.scroll_left)
        .unwrap_or(0.0);
    Ok(Value::from_number(f64::from(x)))
}

pub(super) fn element_scroll_left_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_f64(vm, host, args, 0).max(0.0);
    let node = this_node(vm, this)?;
    if matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node) {
        let y = with_state(|s| s.scroll_y);
        with_state_mut(|s| {
            s.scroll_x = value;
            s.page.layout.set_page_scroll(value as f32, y as f32);
            s.page.mark_mutated();
        });
    } else {
        set_internal(
            vm,
            host,
            this,
            "__ks_scroll_left",
            Value::from_number(value),
        );
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn selector_error(msg: String) -> JsError {
    JsError::new(ErrorKind::SyntaxError, msg)
}

pub(super) fn element_matches(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let matched = with_state_mut(|s| s.page.matches(node, &selector)).map_err(selector_error)?;
    Ok(if matched { Value::TRUE } else { Value::FALSE })
}

pub(super) fn element_closest(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found = with_state_mut(|s| s.page.closest(node, &selector)).map_err(selector_error)?;
    Ok(wrap_opt(vm, found))
}

pub(super) fn element_query_selector(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found =
        with_state_mut(|s| s.page.query_selector(node, &selector)).map_err(selector_error)?;
    Ok(wrap_opt(vm, found))
}

pub(super) fn element_query_selector_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found =
        with_state_mut(|s| s.page.query_selector_all(node, &selector)).map_err(selector_error)?;
    Ok(node_list_value(vm, host, found, false))
}

pub(super) fn element_get_elements_by_tag_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let tag = arg_str(vm, host, args, 0);
    collection_by_tag_name(vm, host, node, &tag)
}

pub(super) fn element_get_elements_by_tag_name_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns = opt_str(vm, host, args, 0).filter(|s| !s.is_empty());
    let local = arg_str(vm, host, args, 1);
    collection_by_tag_name_ns(vm, host, node, ns, &local)
}

pub(super) fn element_get_elements_by_class_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let names = arg_str(vm, host, args, 0);
    collection_by_class_name(vm, host, node, &names)
}

pub(super) fn element_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    for child in nodes {
        dom_insert_before(vm, host, node, child, None)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn element_prepend(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    let reference = first_child_of(vm, node);
    for child in nodes {
        dom_insert_before(vm, host, node, child, reference)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn element_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::Before)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn element_after(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::After)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn element_replace_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::ReplaceWith)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn element_replace_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    remove_all_children(vm, host, node);
    let nodes = args_to_nodes(vm, host, args)?;
    for child in nodes {
        dom_insert_before(vm, host, node, child, None)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn element_remove(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(parent) = parent_of(vm, node) {
        dom_remove_child(vm, host, parent, node)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn insert_adjacent_nodes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    position: &str,
    nodes: Vec<NodeId>,
) -> Result<(), JsError> {
    match position {
        "beforebegin" => {
            if let Some(parent) = parent_of(vm, node) {
                for n in nodes {
                    dom_insert_before(vm, host, parent, n, Some(node))?;
                }
            }
        }
        "afterbegin" => {
            let reference = first_child_of(vm, node);
            for n in nodes {
                dom_insert_before(vm, host, node, n, reference)?;
            }
        }
        "beforeend" => {
            for n in nodes {
                dom_insert_before(vm, host, node, n, None)?;
            }
        }
        "afterend" => {
            if let Some(parent) = parent_of(vm, node) {
                let reference = viable_next_sibling(vm, node, &nodes);
                for n in nodes {
                    dom_insert_before(vm, host, parent, n, reference)?;
                }
            }
        }
        _ => {
            return Err(JsError::new(
                ErrorKind::SyntaxError,
                "insertAdjacent position must be one of 'beforebegin', 'afterbegin', 'beforeend', or 'afterend'",
            ));
        }
    }
    Ok(())
}

pub(super) fn element_insert_adjacent_html(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let position = arg_str(vm, host, args, 0).to_ascii_lowercase();
    let html = arg_str(vm, host, args, 1);
    let context = if matches!(position.as_str(), "beforebegin" | "afterend") {
        parent_of(vm, node).unwrap_or(node)
    } else {
        node
    };
    let nodes = parse_html_fragment_nodes(vm, context, &html);
    insert_adjacent_nodes(vm, host, node, &position, nodes)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn element_insert_adjacent_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let position = arg_str(vm, host, args, 0).to_ascii_lowercase();
    let element_val = arg(args, 1);
    let Some(element) = WaveWindState::unwrap_node(vm, element_val) else {
        return Ok(Value::NULL);
    };
    insert_adjacent_nodes(vm, host, node, &position, vec![element])?;
    Ok(element_val)
}

pub(super) fn element_insert_adjacent_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let position = arg_str(vm, host, args, 0).to_ascii_lowercase();
    let text = arg_str(vm, host, args, 1);
    let text_node = with_state_mut(|s| s.page.create_text_node(&text));
    insert_adjacent_nodes(vm, host, node, &position, vec![text_node])?;
    Ok(Value::UNDEFINED)
}

pub(super) fn element_get_bounding_client_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (x, y, w, h) = element_bounding_rect(vm, node);
    Ok(make_dom_rect(
        vm,
        host,
        f64::from(x),
        f64::from(y),
        f64::from(w),
        f64::from(h),
    ))
}

pub(super) fn element_get_client_rects(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let rects = with_state_mut(|s| s.page.client_rects(node));
    let mut items = Vec::with_capacity(rects.len());
    for rect in rects {
        items.push(make_dom_rect(
            vm,
            host,
            f64::from(rect.x),
            f64::from(rect.y),
            f64::from(rect.width),
            f64::from(rect.height),
        ));
    }
    Ok(make_js_array(vm, host, &items, None))
}

pub(super) fn apply_element_scroll(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
    left: Option<f64>,
    top: Option<f64>,
) {
    let is_document =
        matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node);
    if is_document {
        let (cur_x, cur_y) = with_state(|s| (s.scroll_x, s.scroll_y));
        let x = left.unwrap_or(cur_x).max(0.0);
        let y = top.unwrap_or(cur_y).max(0.0);
        with_state_mut(|s| {
            s.scroll_x = x;
            s.scroll_y = y;
            s.page.layout.set_page_scroll(x as f32, y as f32);
            s.page.mark_mutated();
        });
    } else {
        if let Some(x) = left {
            set_internal(
                vm,
                host,
                this,
                "__ks_scroll_left",
                Value::from_number(x.max(0.0)),
            );
        }
        if let Some(y) = top {
            set_internal(
                vm,
                host,
                this,
                "__ks_scroll_top",
                Value::from_number(y.max(0.0)),
            );
        }
    }
}

pub(super) fn scroll_coords_from_args(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> (Option<f64>, Option<f64>) {
    let first = arg(args, 0);
    if first.is_object() {
        let left = get_prop(vm, host, first, "left")
            .ok()
            .filter(|v| !v.is_undefined())
            .map(|v| f64_of(vm, host, v));
        let top = get_prop(vm, host, first, "top")
            .ok()
            .filter(|v| !v.is_undefined())
            .map(|v| f64_of(vm, host, v));
        (left, top)
    } else if args.len() >= 2 || first.is_number() {
        let x = f64_of(vm, host, first);
        let y = if args.len() >= 2 {
            f64_of(vm, host, arg(args, 1))
        } else {
            0.0
        };
        (Some(x), Some(y))
    } else {
        (None, None)
    }
}

pub(super) fn element_scroll(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (x, y) = scroll_coords_from_args(vm, host, args);
    apply_element_scroll(vm, host, this, node, x, y);
    Ok(Value::UNDEFINED)
}

pub(super) fn element_scroll_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    element_scroll(vm, host, this, args)
}

pub(super) fn element_scroll_by(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (dx, dy) = scroll_coords_from_args(vm, host, args);
    let is_document =
        matches!(node_kind(vm, node), Some(NodeKind::Document)) && !is_fragment(vm, node);
    let (cur_x, cur_y) = if is_document {
        with_state(|s| (s.scroll_x, s.scroll_y))
    } else {
        let x = get_internal(vm, host, this, "__ks_scroll_left")
            .map(|v| f64_of(vm, host, v))
            .unwrap_or(0.0);
        let y = get_internal(vm, host, this, "__ks_scroll_top")
            .map(|v| f64_of(vm, host, v))
            .unwrap_or(0.0);
        (x, y)
    };
    let left = dx.map(|d| (cur_x + d).max(0.0));
    let top = dy.map(|d| (cur_y + d).max(0.0));
    apply_element_scroll(vm, host, this, node, left, top);
    Ok(Value::UNDEFINED)
}

pub(super) fn element_scroll_into_view(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (_x, y, _w, h) = element_bounding_rect(vm, node);
    let (scroll_y, viewport_h) =
        with_state(|s| (s.scroll_y, f64::from(s.page.doc.viewport().height)));
    let mut target = scroll_y;
    if f64::from(y) < scroll_y {
        target = f64::from(y).max(0.0);
    } else if f64::from(y + h) > scroll_y + viewport_h {
        target = (f64::from(y + h) - viewport_h).max(0.0);
    }
    if (target - scroll_y).abs() > 0.01 {
        let scroll_x = with_state(|s| s.scroll_x);
        with_state_mut(|s| {
            s.scroll_y = target;
            s.page
                .layout
                .set_page_scroll(scroll_x as f32, target as f32);
            s.page.mark_mutated();
        });
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn element_set_pointer_capture(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = arg_i32(vm, host, args, 0);
    set_internal(vm, host, this, "__ks_pointer_capture", Value::from_i32(id));
    Ok(Value::UNDEFINED)
}

pub(super) fn element_release_pointer_capture(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = arg_i32(vm, host, args, 0);
    let current = get_internal(vm, host, this, "__ks_pointer_capture")
        .and_then(|v| v.as_i32())
        .unwrap_or(id);
    if current == id {
        let key = vm.intern("__ks_pointer_capture");
        let _ = wind::vm::delete_property(vm, host, this, key)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn element_has_pointer_capture(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = arg_i32(vm, host, args, 0);
    let current = get_internal(vm, host, this, "__ks_pointer_capture").and_then(|v| v.as_i32());
    Ok(if current == Some(id) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}
