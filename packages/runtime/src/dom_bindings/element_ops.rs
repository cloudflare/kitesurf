// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element selectors, DOM mutation, adjacent insertion, geometry and scrolling.

use markup5ever::LocalName;
use style::properties::{PropertyDeclarationId, PropertyId};
use wave_dom::{Damage, ImageResourceState, NodeId, NodeKind, ReplacedData};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{
    WaveWindState, install_data, make_dom_rect, make_js_array, with_state, with_state_mut,
};
use crate::traits::WaveNode;
use crate::traits::{WaveDocument, WaveElement, WaveGeometry, WavePage};
use crate::wind_interface;

use super::collections::{
    bump_dom_epoch, collection_by_class_name, collection_by_tag_name, collection_by_tag_name_ns,
    is_in_main_document, make_collection_object, refresh_collection,
};
use super::dom_rect::{dict_f64, make_dom_point, make_dom_quad, point_init};
use super::event_target::{dispatch_event_on, dispatch_simple_event};
use super::helpers::{
    arg, arg_bool, arg_f64, arg_i32, arg_str, attr_bool, attr_reflect_get, attr_string,
    ext_notify_child_list, f64_of, first_child_of, get_internal, get_prop, get_prop_str,
    is_fragment, next_sibling_of, node_children, node_kind, node_list_value, opt_str, parent_of,
    remove_attr_raw, set_attr_raw, set_bool_attr, set_internal, str_of, str_value, this_node,
    throw_dom_exception, wrap_node, wrap_opt,
};
use super::mutation::{
    RelativeInsert, args_to_nodes, dom_insert_before, dom_remove_child, insert_relative,
    on_subtree_connected, parse_html_fragment_nodes, viable_next_sibling,
};
use super::named_props::{register_named_subtree, unregister_named_subtree};
use super::node::{invalidate_style_sheet_if_style, pre_insert_validity, queue_script_parent_if_needed};

pub(super) fn element_scroll_metrics(
    _vm: &mut Vm,
    node: NodeId,
) -> Option<wave_layout::query::ScrollMetrics> {
    with_state_mut(|s| s.page.scroll_metrics(node))
}

fn node_local_name(page: &WavePage, node: NodeId) -> String {
    page.local_name(node)
        .map(|name| {
            let text: &str = name.as_ref();
            text.to_owned()
        })
        .unwrap_or_default()
}

fn attr_f64(page: &WavePage, node: NodeId, name: &str) -> Option<f64> {
    page.get_attribute(node, &LocalName::from(name))
        .and_then(|(_, value)| value.trim().parse::<f64>().ok())
}

fn svg_root_ancestor(page: &WavePage, node: NodeId) -> Option<NodeId> {
    let mut current = Some(node);
    while let Some(candidate) = current {
        if page.node_type(candidate) == 1
            && page.namespace(candidate).is_some_and(|ns| ns.is_svg())
            && node_local_name(page, candidate) == "svg"
        {
            return Some(candidate);
        }
        current = page.parent_node(candidate);
    }
    None
}

fn svg_view_box(page: &WavePage, svg: NodeId) -> Option<(f64, f64, f64, f64)> {
    let raw = page
        .get_attribute(svg, &LocalName::from("viewBox"))
        .map(|(_, value)| value.to_owned())?;
    let nums: Vec<f64> = raw
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<f64>().ok())
        .collect();
    if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        Some((nums[0], nums[1], nums[2], nums[3]))
    } else {
        None
    }
}

fn svg_shape_rect(page: &WavePage, node: NodeId) -> Option<PhysicalRect> {
    let tag = node_local_name(page, node);
    let num = |name: &str| attr_f64(page, node, name).unwrap_or(0.0);
    let rect = match tag.as_str() {
        "rect" | "image" | "use" => PhysicalRect {
            x: num("x") as f32,
            y: num("y") as f32,
            width: num("width") as f32,
            height: num("height") as f32,
        },
        "circle" => {
            let r = num("r");
            PhysicalRect {
                x: (num("cx") - r) as f32,
                y: (num("cy") - r) as f32,
                width: (r * 2.0) as f32,
                height: (r * 2.0) as f32,
            }
        }
        "ellipse" => {
            let rx = num("rx");
            let ry = num("ry");
            PhysicalRect {
                x: (num("cx") - rx) as f32,
                y: (num("cy") - ry) as f32,
                width: (rx * 2.0) as f32,
                height: (ry * 2.0) as f32,
            }
        }
        "line" => {
            let (x1, y1) = (num("x1"), num("y1"));
            let (x2, y2) = (num("x2"), num("y2"));
            PhysicalRect {
                x: x1.min(x2) as f32,
                y: y1.min(y2) as f32,
                width: (x1 - x2).abs() as f32,
                height: (y1 - y2).abs() as f32,
            }
        }
        _ => return None,
    };
    (rect.width > 0.0 || rect.height > 0.0).then_some(rect)
}

fn svg_child_rect(page: &mut WavePage, node: NodeId) -> Option<PhysicalRect> {
    let svg = svg_root_ancestor(page, node)?;
    if svg == node {
        return None;
    }
    let root = page.bounding_client_rect(svg);
    if root.width <= 0.0 && root.height <= 0.0 {
        return None;
    }
    let Some(local) = svg_shape_rect(page, node) else {
        return Some(root);
    };
    let (vx, vy, vw, vh) = svg_view_box(page, svg).unwrap_or((
        0.0,
        0.0,
        f64::from(root.width).max(1.0),
        f64::from(root.height).max(1.0),
    ));
    let sx = f64::from(root.width) / vw;
    let sy = f64::from(root.height) / vh;
    Some(PhysicalRect {
        x: root.x + ((f64::from(local.x) - vx) * sx) as f32,
        y: root.y + ((f64::from(local.y) - vy) * sy) as f32,
        width: (f64::from(local.width) * sx) as f32,
        height: (f64::from(local.height) * sy) as f32,
    })
}

fn node_client_rect(page: &mut WavePage, node: NodeId) -> PhysicalRect {
    if super::html_element::hidden_by_closed_details(page, node) {
        return PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
    }
    let svg = svg_child_rect(page, node);
    if let Some(rect) = svg
        && rect.width > 0.0
        && rect.height > 0.0
    {
        return rect;
    }
    let rect = page.bounding_client_rect(node);
    if rect.width > 0.0 || rect.height > 0.0 {
        return rect;
    }
    svg.unwrap_or(rect)
}

fn node_client_rects(page: &mut WavePage, node: NodeId) -> Vec<PhysicalRect> {
    if super::html_element::hidden_by_closed_details(page, node) {
        return Vec::new();
    }
    if let Some(rect) = svg_child_rect(page, node)
        && rect.width > 0.0
        && rect.height > 0.0
    {
        return vec![rect];
    }
    let rects = page.client_rects(node);
    if !rects.is_empty() {
        return rects;
    }
    let rect = node_client_rect(page, node);
    if rect.width > 0.0 || rect.height > 0.0 {
        vec![rect]
    } else {
        Vec::new()
    }
}

fn zero_unloaded_images(state: &mut WaveWindState) {
    let root = state.page.document_root();
    let images = state.page.get_elements_by_tag_name(root, "img");
    let mut changed = false;
    for node in images {
        if state
            .page
            .doc
            .element(node)
            .and_then(|el| el.replaced())
            .is_some()
        {
            continue;
        }
        let src = state
            .page
            .get_attribute(node, &LocalName::from("src"))
            .map(|(_, value)| value.to_owned())
            .filter(|value| !value.trim().is_empty());
        let Some(src) = src else { continue };
        let Some(slot) = state.page.doc.replaced_mut(node) else {
            continue;
        };
        *slot = Some(Box::new(ReplacedData::Image(ImageResourceState {
            src: std::sync::Arc::from(src.as_str()),
            natural_width: 0.0,
            natural_height: 0.0,
            loaded: false,
            dims_only: false,
            request_id: 0,
            failed: false,
        })));
        state.page.doc.mark_node_dirty(node, false, true);
        state
            .page
            .doc
            .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        changed = true;
    }
    if changed {
        state.page.layout_dirty = true;
    }
}

fn sync_page_scroll(state: &mut WaveWindState) {
    zero_unloaded_images(state);
    let x = state.scroll_x as f32;
    let y = state.scroll_y as f32;
    state.page.layout.set_page_scroll(x, y);
}

fn computed_text(page: &mut WavePage, node: NodeId, prop: &str) -> String {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return String::new();
    };
    let Some(longhand) = id.longhand_id() else {
        return String::new();
    };
    page.doc
        .with_computed_style(node, |cv| {
            cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand))
        })
        .unwrap_or_default()
}

fn node_scrollable_axis(page: &mut WavePage, node: NodeId, prop: &str, hidden: bool) -> bool {
    let value = computed_text(page, node, prop);
    let value = value.trim();
    matches!(value, "auto" | "scroll" | "overlay") || (hidden && value == "hidden")
}

fn node_layout_scroll(page: &mut WavePage, node: NodeId) -> Option<(f64, f64)> {
    page.ensure_layout();
    let frag = page
        .layout
        .fragments()
        .fragments_for_node(node)
        .first()
        .copied()?;
    let offset = page.layout.scroll().get(frag);
    Some((f64::from(offset.x), f64::from(offset.y)))
}

fn set_node_layout_scroll(page: &mut WavePage, node: NodeId, x: f64, y: f64) -> bool {
    page.ensure_layout();
    let Some(frag) = page
        .layout
        .fragments()
        .fragments_for_node(node)
        .first()
        .copied()
    else {
        return false;
    };
    page.layout.scroll_mut().set(
        frag,
        PhysicalPoint {
            x: x as f32,
            y: y as f32,
        },
    );
    true
}

fn dispatch_document_scroll(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let doc_root = with_state(|s| s.page.document_root());
    let target = wrap_node(vm, doc_root);
    let event = crate::web_apis::create_event_obj(vm, host, "Event", "scroll", true, false);
    let _ = dispatch_event_on(
        vm,
        host,
        crate::events::TargetKey::Node(doc_root),
        target,
        event,
    );
}

fn dispatch_element_scroll(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let _ = dispatch_simple_event(vm, host, node, "scroll", false, false);
}

fn element_scroll_offsets(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
) -> (f64, f64) {
    let x = get_internal(vm, host, this, "__ks_scroll_left")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or_else(|| {
            with_state_mut(|s| s.page.scroll_metrics(node))
                .map(|m| f64::from(m.scroll_left))
                .unwrap_or(0.0)
        });
    let y = get_internal(vm, host, this, "__ks_scroll_top")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or_else(|| {
            with_state_mut(|s| s.page.scroll_metrics(node))
                .map(|m| f64::from(m.scroll_top))
                .unwrap_or(0.0)
        });
    (x, y)
}

pub(super) fn element_bounding_rect(_vm: &mut Vm, node: NodeId) -> (f32, f32, f32, f32) {
    let rect = with_state_mut(|s| {
        sync_page_scroll(s);
        node_client_rect(&mut s.page, node)
    });
    (rect.x, rect.y, rect.width, rect.height)
}

pub(super) fn element_client_width(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if with_state(|s| s.page.document_element() == Some(node)) {
        let width = with_state(|s| s.page.doc.viewport().width);
        return Ok(Value::from_number(f64::from(width)));
    }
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
    if with_state(|s| s.page.document_element() == Some(node)) {
        let height = with_state(|s| s.page.doc.viewport().height);
        return Ok(Value::from_number(f64::from(height)));
    }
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
    apply_element_scroll(vm, host, this, node, None, Some(value));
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
    apply_element_scroll(vm, host, this, node, Some(value), None);
    Ok(Value::UNDEFINED)
}

pub(super) fn selector_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, msg: String) -> JsError {
    throw_dom_exception(vm, host, "SyntaxError", &msg)
}

pub(super) fn element_matches(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let matched = with_state_mut(|s| s.page.matches(node, &selector))
        .map_err(|msg| selector_error(vm, host, msg))?;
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
    let found = with_state_mut(|s| s.page.closest(node, &selector))
        .map_err(|msg| selector_error(vm, host, msg))?;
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
    let found = with_state_mut(|s| s.page.query_selector(node, &selector))
        .map_err(|msg| selector_error(vm, host, msg))?;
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
    let found = with_state_mut(|s| s.page.query_selector_all(node, &selector))
        .map_err(|msg| selector_error(vm, host, msg))?;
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
    invalidate_style_sheet_if_style(vm, host, node);
    queue_script_parent_if_needed(vm, node);
    crate::run_sync_scripts(vm, host);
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
    invalidate_style_sheet_if_style(vm, host, node);
    queue_script_parent_if_needed(vm, node);
    crate::run_sync_scripts(vm, host);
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
    if let Some(parent) = parent_of(vm, node) {
        invalidate_style_sheet_if_style(vm, host, parent);
        queue_script_parent_if_needed(vm, parent);
    }
    crate::run_sync_scripts(vm, host);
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
    if let Some(parent) = parent_of(vm, node) {
        invalidate_style_sheet_if_style(vm, host, parent);
        queue_script_parent_if_needed(vm, parent);
    }
    crate::run_sync_scripts(vm, host);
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
    crate::run_sync_scripts(vm, host);
    Ok(Value::UNDEFINED)
}

pub(super) fn element_replace_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    let old_children = node_children(vm, node);
    let in_main = is_in_main_document(vm, node);
    let mut added: Vec<NodeId> = Vec::new();
    for &child in &nodes {
        if is_fragment(vm, child) {
            added.extend(node_children(vm, child));
        } else {
            added.push(child);
        }
    }
    let mut fragment_sources: Vec<NodeId> = Vec::new();
    for child in &nodes {
        if is_fragment(vm, *child) {
            fragment_sources.push(*child);
        }
    }
    let old_fragment_children: Vec<(NodeId, Vec<NodeId>)> = fragment_sources
        .iter()
        .map(|&frag| (frag, node_children(vm, frag)))
        .collect();
    with_state_mut(|s| {
        for &child in &old_children {
            s.page.remove_child(node, child);
        }
        for &child in &added {
            if let Some(old_parent) = s.page.parent_node(child) {
                s.page.remove_child(old_parent, child);
            }
            s.page.append_child(node, child);
        }
    });
    for (frag, kids) in old_fragment_children {
        if !kids.is_empty() {
            ext_notify_child_list(frag, &[], &kids, None, None);
        }
    }
    bump_dom_epoch();
    ext_notify_child_list(node, &added, &old_children, None, None);
    if in_main {
        for &child in &old_children {
            unregister_named_subtree(vm, host, child);
        }
        for &child in &added {
            register_named_subtree(vm, host, child);
        }
    }
    for &child in &added {
        on_subtree_connected(vm, child);
    }
    invalidate_style_sheet_if_style(vm, host, node);
    queue_script_parent_if_needed(vm, node);
    crate::run_sync_scripts(vm, host);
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
) -> Result<bool, JsError> {
    if !matches!(
        position,
        "beforebegin" | "afterbegin" | "beforeend" | "afterend"
    ) {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "insertAdjacent position must be one of 'beforebegin', 'afterbegin', 'beforeend', or 'afterend'",
        ));
    }
    let parent = if matches!(position, "beforebegin" | "afterend") {
        parent_of(vm, node)
    } else {
        Some(node)
    };
    let Some(parent) = parent else {
        return Ok(false);
    };
    let reference = match position {
        "beforebegin" => Some(node),
        "afterbegin" => first_child_of(vm, node),
        "beforeend" => None,
        _ => viable_next_sibling(vm, node, &nodes),
    };
    for n in nodes {
        pre_insert_validity(vm, host, parent, n, reference)?;
        dom_insert_before(vm, host, parent, n, reference)?;
    }
    invalidate_style_sheet_if_style(vm, host, parent);
    queue_script_parent_if_needed(vm, parent);
    crate::run_sync_scripts(vm, host);
    Ok(true)
}

fn mark_fragment_scripts_started(nodes: &[NodeId]) {
    let mut scripts = Vec::new();
    with_state(|s| {
        let mut stack: Vec<NodeId> = nodes.to_vec();
        while let Some(node) = stack.pop() {
            let is_script = s.page.namespace(node).is_some_and(|ns| ns.is_html())
                && s.page.local_name(node).is_some_and(|name| {
                    let text: &str = name.as_ref();
                    text == "script"
                });
            if is_script {
                scripts.push(node);
            }
            stack.extend(s.page.child_nodes(node));
        }
    });
    for node in scripts {
        crate::mark_script_started(node);
    }
}

pub(super) fn element_insert_adjacent_html(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let position = arg_str(vm, host, args, 0).to_ascii_lowercase();
    if !matches!(
        position.as_str(),
        "beforebegin" | "afterbegin" | "beforeend" | "afterend"
    ) {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "insertAdjacentHTML position is invalid.",
        ));
    }
    let html = arg_str(vm, host, args, 1);
    let context = if matches!(position.as_str(), "beforebegin" | "afterend") {
        let Some(parent) = parent_of(vm, node) else {
            return Err(throw_dom_exception(
                vm,
                host,
                "NoModificationAllowedError",
                "The element has no parent node.",
            ));
        };
        if matches!(node_kind(vm, parent), Some(NodeKind::Document)) {
            return Err(throw_dom_exception(
                vm,
                host,
                "NoModificationAllowedError",
                "Cannot insert relative to the document element.",
            ));
        }
        parent
    } else {
        node
    };
    let nodes = parse_html_fragment_nodes(vm, context, &html);
    mark_fragment_scripts_started(&nodes);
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
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Failed to execute 'insertAdjacentElement': parameter 2 is not of type 'Element'.",
        ));
    };
    if node_kind(vm, element) != Some(NodeKind::Element) {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Failed to execute 'insertAdjacentElement': parameter 2 is not of type 'Element'.",
        ));
    }
    if !insert_adjacent_nodes(vm, host, node, &position, vec![element])? {
        return Ok(Value::NULL);
    }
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
    let rects = with_state_mut(|s| {
        sync_page_scroll(s);
        node_client_rects(&mut s.page, node)
    });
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

#[derive(Clone, Copy)]
enum BoxKind {
    Margin,
    Border,
    Padding,
    Content,
}

#[derive(Clone, Copy, Default)]
struct BoxEdges {
    margin: [f64; 4],
    border: [f64; 4],
    padding: [f64; 4],
}

#[derive(Clone, Copy)]
struct BoxFrame {
    x: f64,
    y: f64,
    sx: f64,
    sy: f64,
}

#[derive(Clone, Copy)]
struct BoxSpace {
    frame: BoxFrame,
    origin: [f64; 2],
}

type QuadPoints = [[f64; 4]; 4];

fn parse_px(text: &str) -> f64 {
    let trimmed = text.trim_start();
    let end = trimmed
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+')))
        .unwrap_or(trimmed.len());
    trimmed[..end].parse::<f64>().unwrap_or(0.0)
}

fn computed_px(page: &mut WavePage, node: NodeId, prop: &str) -> f64 {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return 0.0;
    };
    let Some(longhand) = id.longhand_id() else {
        return 0.0;
    };
    let text = page.doc.with_computed_style(node, |cv| {
        cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand))
    });
    parse_px(&text.unwrap_or_default())
}

fn read_box_edges(page: &mut WavePage, node: NodeId) -> BoxEdges {
    let margin = [
        computed_px(page, node, "margin-top"),
        computed_px(page, node, "margin-right"),
        computed_px(page, node, "margin-bottom"),
        computed_px(page, node, "margin-left"),
    ];
    let border = [
        computed_px(page, node, "border-top-width"),
        computed_px(page, node, "border-right-width"),
        computed_px(page, node, "border-bottom-width"),
        computed_px(page, node, "border-left-width"),
    ];
    let padding = [
        computed_px(page, node, "padding-top"),
        computed_px(page, node, "padding-right"),
        computed_px(page, node, "padding-bottom"),
        computed_px(page, node, "padding-left"),
    ];
    BoxEdges {
        margin,
        border,
        padding,
    }
}

fn box_local_origin(edges: &BoxEdges, kind: BoxKind) -> (f64, f64) {
    let border_left = edges.border[3];
    let border_top = edges.border[0];
    match kind {
        BoxKind::Margin => (-edges.margin[3], -edges.margin[0]),
        BoxKind::Border => (0.0, 0.0),
        BoxKind::Padding => (border_left, border_top),
        BoxKind::Content => (
            border_left + edges.padding[3],
            border_top + edges.padding[0],
        ),
    }
}

fn box_edge_adjust(
    edges: &BoxEdges,
    kind: BoxKind,
    index: usize,
    count: usize,
) -> (f64, f64, f64, f64) {
    let first = index == 0;
    let last = index + 1 == count;
    let (bt, br, bb, bl) = (
        edges.border[0],
        edges.border[1],
        edges.border[2],
        edges.border[3],
    );
    let (pt, pr, pb, pl) = (
        edges.padding[0],
        edges.padding[1],
        edges.padding[2],
        edges.padding[3],
    );
    let (mt, mr, mb, ml) = (
        edges.margin[0],
        edges.margin[1],
        edges.margin[2],
        edges.margin[3],
    );
    match kind {
        BoxKind::Margin => (
            if first { -ml } else { 0.0 },
            -mt,
            if last { mr } else { 0.0 },
            mb,
        ),
        BoxKind::Border => (0.0, 0.0, 0.0, 0.0),
        BoxKind::Padding => (
            if first { bl } else { 0.0 },
            bt,
            if last { -br } else { 0.0 },
            -bb,
        ),
        BoxKind::Content => (
            if first { bl + pl } else { 0.0 },
            bt + pt,
            if last { -(br + pr) } else { 0.0 },
            -(bb + pb),
        ),
    }
}

fn is_document_root(s: &WaveWindState, node: NodeId) -> bool {
    matches!(
        s.page.doc.links(node).map(|l| l.kind),
        Some(NodeKind::Document)
    ) && !s.page.is_fragment(node)
}

fn layout_rects(s: &mut WaveWindState, node: NodeId) -> Vec<PhysicalRect> {
    node_client_rects(&mut s.page, node)
}

fn document_rect(s: &mut WaveWindState) -> PhysicalRect {
    let doc_el = s.page.document_element();
    let metrics = doc_el.and_then(|el| s.page.scroll_metrics(el));
    let (width, height) = match metrics {
        Some(m) => (m.client_width, m.client_height),
        None => {
            let viewport = s.page.doc.viewport();
            (viewport.width, viewport.height)
        }
    };
    PhysicalRect {
        x: 0.0,
        y: 0.0,
        width,
        height,
    }
}

fn valid_scale(value: f64) -> f64 {
    if value.is_finite() && value.abs() > 1e-9 {
        value
    } else {
        1.0
    }
}

fn node_scale(s: &WaveWindState, node: NodeId, rect: PhysicalRect) -> (f64, f64) {
    let tree = s.page.layout.fragments();
    let frags = tree.fragments_for_node(node);
    if frags.len() != 1 {
        return (1.0, 1.0);
    }
    let Some(frag) = tree.get(frags[0]) else {
        return (1.0, 1.0);
    };
    let lw = f64::from(frag.border_rect.width);
    let lh = f64::from(frag.border_rect.height);
    let sx = if lw > 0.0 {
        f64::from(rect.width) / lw
    } else {
        1.0
    };
    let sy = if lh > 0.0 {
        f64::from(rect.height) / lh
    } else {
        1.0
    };
    (valid_scale(sx), valid_scale(sy))
}

fn node_box_frame_and_edges(node: NodeId) -> Option<(BoxFrame, BoxEdges)> {
    with_state_mut(|s| {
        if is_document_root(s, node) {
            let frame = BoxFrame {
                x: 0.0,
                y: 0.0,
                sx: 1.0,
                sy: 1.0,
            };
            return Some((frame, BoxEdges::default()));
        }
        let rects = layout_rects(s, node);
        let first = *rects.first()?;
        let (sx, sy) = node_scale(s, node, first);
        let edges = read_box_edges(&mut s.page, node);
        Some((
            BoxFrame {
                x: f64::from(first.x),
                y: f64::from(first.y),
                sx,
                sy,
            },
            edges,
        ))
    })
}

fn box_space(node: NodeId, kind: BoxKind) -> Option<BoxSpace> {
    let (frame, edges) = node_box_frame_and_edges(node)?;
    let (ox, oy) = box_local_origin(&edges, kind);
    Some(BoxSpace {
        frame,
        origin: [ox, oy],
    })
}

fn viewport_space() -> BoxSpace {
    BoxSpace {
        frame: BoxFrame {
            x: 0.0,
            y: 0.0,
            sx: 1.0,
            sy: 1.0,
        },
        origin: [0.0, 0.0],
    }
}

fn quad_from_rect(x: f64, y: f64, width: f64, height: f64) -> QuadPoints {
    [
        [x, y, 0.0, 1.0],
        [x + width, y, 0.0, 1.0],
        [x + width, y + height, 0.0, 1.0],
        [x, y + height, 0.0, 1.0],
    ]
}

fn map_space_point(from: BoxSpace, to: BoxSpace, p: [f64; 4]) -> [f64; 4] {
    let vx = from.frame.x + (p[0] + from.origin[0]) * from.frame.sx;
    let vy = from.frame.y + (p[1] + from.origin[1]) * from.frame.sy;
    let tx = (vx - to.frame.x) / to.frame.sx - to.origin[0];
    let ty = (vy - to.frame.y) / to.frame.sy - to.origin[1];
    [tx, ty, p[2], p[3]]
}

fn map_space_quad(from: BoxSpace, to: BoxSpace, quad: QuadPoints) -> QuadPoints {
    let mut out = [[0.0; 4]; 4];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = map_space_point(from, to, quad[i]);
    }
    out
}

fn quads_for_node(node: NodeId, kind: BoxKind) -> Vec<QuadPoints> {
    with_state_mut(|s| {
        if is_document_root(s, node) {
            let r = document_rect(s);
            let quad = quad_from_rect(
                f64::from(r.x),
                f64::from(r.y),
                f64::from(r.width),
                f64::from(r.height),
            );
            return vec![quad];
        }
        let rects = layout_rects(s, node);
        if rects.is_empty() {
            return Vec::new();
        }
        let (sx, sy) = node_scale(s, node, rects[0]);
        let edges = read_box_edges(&mut s.page, node);
        let count = rects.len();
        let mut out = Vec::with_capacity(count);
        for (i, rect) in rects.iter().enumerate() {
            let (left, top, right, bottom) = box_edge_adjust(&edges, kind, i, count);
            let x0 = f64::from(rect.x) + left * sx;
            let y0 = f64::from(rect.y) + top * sy;
            let x1 = f64::from(rect.x) + f64::from(rect.width) + right * sx;
            let y1 = f64::from(rect.y) + f64::from(rect.height) + bottom * sy;
            out.push(quad_from_rect(x0, y0, x1 - x0, y1 - y0));
        }
        out
    })
}

fn options_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    key: &str,
) -> Option<String> {
    if !options.is_object() {
        return None;
    }
    let value = get_prop(vm, host, options, key).ok()?;
    if value.is_undefined() || value.is_null() {
        return None;
    }
    Some(str_of(vm, host, value))
}

fn options_box(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    key: &str,
) -> Result<BoxKind, JsError> {
    let Some(raw) = options_string(vm, host, options, key) else {
        return Ok(BoxKind::Border);
    };
    match raw.as_str() {
        "margin" => Ok(BoxKind::Margin),
        "border" => Ok(BoxKind::Border),
        "padding" => Ok(BoxKind::Padding),
        "content" => Ok(BoxKind::Content),
        _ => Err(JsError::new(ErrorKind::TypeError, "Invalid box value")),
    }
}

fn options_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    key: &str,
) -> Result<Option<NodeId>, JsError> {
    if !options.is_object() {
        return Ok(None);
    }
    let value = get_prop(vm, host, options, key).unwrap_or(Value::UNDEFINED);
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    WaveWindState::unwrap_node(vm, value)
        .map(Some)
        .ok_or_else(|| JsError::new(ErrorKind::TypeError, "relativeTo is not a Node"))
}

fn relative_space_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
) -> Result<Option<BoxSpace>, JsError> {
    let Some(node) = options_node(vm, host, options, "relativeTo")? else {
        return Ok(None);
    };
    let Some(space) = box_space(node, BoxKind::Border) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotFoundError",
            "The relative node has no layout box",
        ));
    };
    Ok(Some(space))
}

fn map_to_relative(quad: QuadPoints, relative: Option<BoxSpace>) -> QuadPoints {
    match relative {
        Some(space) => map_space_quad(viewport_space(), space, quad),
        None => quad,
    }
}

fn from_node_arg(vm: &mut Vm, args: &[Value], index: usize) -> Result<NodeId, JsError> {
    WaveWindState::unwrap_node(vm, arg(args, index))
        .ok_or_else(|| JsError::new(ErrorKind::TypeError, "from is not a Node"))
}

fn quad_from_arg(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> QuadPoints {
    let names = ["p1", "p2", "p3", "p4"];
    let mut pts = [[0.0, 0.0, 0.0, 1.0]; 4];
    for (i, &name) in names.iter().enumerate() {
        let point = if value.is_nullish() {
            Value::UNDEFINED
        } else {
            get_prop(vm, host, value, name).unwrap_or(Value::UNDEFINED)
        };
        pts[i] = point_init(vm, host, point);
    }
    pts
}

fn rect_from_arg(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> QuadPoints {
    let x = dict_f64(vm, host, value, "x", 0.0);
    let y = dict_f64(vm, host, value, "y", 0.0);
    let width = dict_f64(vm, host, value, "width", 0.0);
    let height = dict_f64(vm, host, value, "height", 0.0);
    quad_from_rect(x, y, width, height)
}

fn convert_quad_between(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: NodeId,
    quad: QuadPoints,
    from: NodeId,
    options: Value,
) -> Result<Value, JsError> {
    let from_box = options_box(vm, host, options, "fromBox")?;
    let to_box = options_box(vm, host, options, "toBox")?;
    let from_space = box_space(from, from_box);
    let to_space = box_space(target, to_box);
    let (Some(fs), Some(ts)) = (from_space, to_space) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotFoundError",
            "The node has no layout box",
        ));
    };
    Ok(make_dom_quad(vm, host, map_space_quad(fs, ts, quad)))
}

fn convert_point_between(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    from: NodeId,
    target: NodeId,
    from_box: BoxKind,
    to_box: BoxKind,
    point: [f64; 4],
) -> Result<[f64; 4], JsError> {
    let from_space = box_space(from, from_box);
    let to_space = box_space(target, to_box);
    let (Some(fs), Some(ts)) = (from_space, to_space) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotFoundError",
            "The node has no layout box",
        ));
    };
    Ok(map_space_point(fs, ts, point))
}

pub(super) fn element_get_box_quads(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = arg(args, 0);
    let kind = options_box(vm, host, options, "box")?;
    let relative = relative_space_arg(vm, host, options)?;
    let raw = quads_for_node(node, kind);
    let mut items = Vec::with_capacity(raw.len());
    for quad in raw {
        let mapped = map_to_relative(quad, relative);
        items.push(make_dom_quad(vm, host, mapped));
    }
    Ok(make_js_array(vm, host, &items, None))
}

pub(super) fn element_convert_quad_from_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = this_node(vm, this)?;
    let quad = quad_from_arg(vm, host, arg(args, 0));
    let from = from_node_arg(vm, args, 1)?;
    convert_quad_between(vm, host, target, quad, from, arg(args, 2))
}

pub(super) fn element_convert_rect_from_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = this_node(vm, this)?;
    let quad = rect_from_arg(vm, host, arg(args, 0));
    let from = from_node_arg(vm, args, 1)?;
    convert_quad_between(vm, host, target, quad, from, arg(args, 2))
}

pub(super) fn element_convert_point_from_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = this_node(vm, this)?;
    let point = point_init(vm, host, arg(args, 0));
    let from = from_node_arg(vm, args, 1)?;
    let options = arg(args, 2);
    let from_box = options_box(vm, host, options, "fromBox")?;
    let to_box = options_box(vm, host, options, "toBox")?;
    let mapped = convert_point_between(vm, host, from, target, from_box, to_box, point)?;
    Ok(make_dom_point(vm, host, mapped))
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
        apply_document_scroll(vm, host, left, top);
        return;
    }
    let (cur_x, cur_y) = element_scroll_offsets(vm, host, this, node);
    let x = left.map(|v| v.max(0.0));
    let y = top.map(|v| v.max(0.0));
    let new_x = x.unwrap_or(cur_x);
    let new_y = y.unwrap_or(cur_y);
    if let Some(v) = x {
        set_internal(vm, host, this, "__ks_scroll_left", Value::from_number(v));
    }
    if let Some(v) = y {
        set_internal(vm, host, this, "__ks_scroll_top", Value::from_number(v));
    }
    if (new_x - cur_x).abs() <= 0.001 && (new_y - cur_y).abs() <= 0.001 {
        return;
    }
    let applied = with_state_mut(|s| {
        s.page.ensure_layout();
        let x_ok = node_scrollable_axis(&mut s.page, node, "overflow-x", true);
        let y_ok = node_scrollable_axis(&mut s.page, node, "overflow-y", true);
        if !x_ok && !y_ok {
            return false;
        }
        let (old_x, old_y) = node_layout_scroll(&mut s.page, node).unwrap_or((0.0, 0.0));
        let target_x = if x_ok { new_x } else { old_x };
        let target_y = if y_ok { new_y } else { old_y };
        set_node_layout_scroll(&mut s.page, node, target_x, target_y)
    });
    if applied {
        dispatch_element_scroll(vm, host, node);
    }
}

fn apply_document_scroll(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    left: Option<f64>,
    top: Option<f64>,
) {
    let (cur_x, cur_y) = with_state(|s| (s.scroll_x, s.scroll_y));
    let x = left.unwrap_or(cur_x).max(0.0);
    let y = top.unwrap_or(cur_y).max(0.0);
    if (x - cur_x).abs() <= 0.001 && (y - cur_y).abs() <= 0.001 {
        return;
    }
    with_state_mut(|s| {
        s.scroll_x = x;
        s.scroll_y = y;
        s.page.layout.set_page_scroll(x as f32, y as f32);
        s.page.mark_mutated();
    });
    dispatch_document_scroll(vm, host);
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
        element_scroll_offsets(vm, host, this, node)
    };
    let left = dx.map(|d| (cur_x + d).max(0.0));
    let top = dy.map(|d| (cur_y + d).max(0.0));
    apply_element_scroll(vm, host, this, node, left, top);
    Ok(Value::UNDEFINED)
}

fn scroll_limits(page: &mut WavePage, viewport_w: f64, viewport_h: f64) -> (f64, f64) {
    let element = page.document_element();
    let metrics = element.and_then(|element| page.scroll_metrics(element));
    match metrics {
        Some(metrics) => (
            (f64::from(metrics.scroll_width) - viewport_w).max(0.0),
            (f64::from(metrics.scroll_height) - viewport_h).max(0.0),
        ),
        None => (0.0, 0.0),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrollAlign {
    Start,
    End,
    Center,
    Nearest,
}

impl ScrollAlign {
    fn parse(value: &str, default: Self) -> Self {
        match value.trim() {
            "start" => Self::Start,
            "end" => Self::End,
            "center" => Self::Center,
            "nearest" => Self::Nearest,
            _ => default,
        }
    }
}

fn align_scroll(
    current: f64,
    start: f64,
    size: f64,
    viewport: f64,
    max: f64,
    align: ScrollAlign,
) -> f64 {
    let target = match align {
        ScrollAlign::Start => start,
        ScrollAlign::End => start + size - viewport,
        ScrollAlign::Center => start + size / 2.0 - viewport / 2.0,
        ScrollAlign::Nearest => {
            if start >= current && start + size <= current + viewport {
                current
            } else if start < current {
                start
            } else {
                start + size - viewport
            }
        }
    };
    target.clamp(0.0, max.max(0.0))
}

fn scroll_ancestor_into_view(
    page: &mut WavePage,
    target: NodeId,
    ancestor: NodeId,
    block: ScrollAlign,
    inline: ScrollAlign,
) -> Option<(f64, f64)> {
    let x_ok = node_scrollable_axis(page, ancestor, "overflow-x", false);
    let y_ok = node_scrollable_axis(page, ancestor, "overflow-y", false);
    if !x_ok && !y_ok {
        return None;
    }
    let metrics = page.scroll_metrics(ancestor)?;
    let container = node_client_rect(page, ancestor);
    let rect = node_client_rect(page, target);
    let cur_x = f64::from(metrics.scroll_left);
    let cur_y = f64::from(metrics.scroll_top);
    let client_w = f64::from(metrics.client_width);
    let client_h = f64::from(metrics.client_height);
    let max_x = (f64::from(metrics.scroll_width) - client_w).max(0.0);
    let max_y = (f64::from(metrics.scroll_height) - client_h).max(0.0);
    let el_x = f64::from(rect.x) - f64::from(container.x) + cur_x;
    let el_y = f64::from(rect.y) - f64::from(container.y) + cur_y;
    let new_x = if x_ok {
        align_scroll(cur_x, el_x, f64::from(rect.width), client_w, max_x, inline)
    } else {
        cur_x
    };
    let new_y = if y_ok {
        align_scroll(cur_y, el_y, f64::from(rect.height), client_h, max_y, block)
    } else {
        cur_y
    };
    if (new_x - cur_x).abs() <= 0.01 && (new_y - cur_y).abs() <= 0.01 {
        return None;
    }
    set_node_layout_scroll(page, ancestor, new_x, new_y);
    Some((new_x, new_y))
}

pub(super) fn element_scroll_into_view(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = arg(args, 0);
    let (block, inline) = if options.is_object() {
        let block_text = get_prop_str(vm, host, options, "block");
        let inline_text = get_prop_str(vm, host, options, "inline");
        (
            ScrollAlign::parse(&block_text, ScrollAlign::Start),
            ScrollAlign::parse(&inline_text, ScrollAlign::Nearest),
        )
    } else if options == Value::FALSE {
        (ScrollAlign::End, ScrollAlign::Nearest)
    } else {
        (ScrollAlign::Start, ScrollAlign::Nearest)
    };
    let (changed, viewport_changed) = with_state_mut(|s| {
        sync_page_scroll(s);
        s.page.ensure_layout();
        let mut changed: Vec<(NodeId, f64, f64)> = Vec::new();
        let html = s.page.document_element();
        let mut ancestor = s.page.parent_node(node);
        while let Some(cur) = ancestor {
            if Some(cur) == html {
                break;
            }
            if let Some((x, y)) = scroll_ancestor_into_view(&mut s.page, node, cur, block, inline) {
                changed.push((cur, x, y));
            }
            ancestor = s.page.parent_node(cur);
        }
        let rect = node_client_rect(&mut s.page, node);
        let viewport = s.page.doc.viewport();
        let viewport_w = f64::from(viewport.width);
        let viewport_h = f64::from(viewport.height);
        let (max_x, max_y) = scroll_limits(&mut s.page, viewport_w, viewport_h);
        let doc_x = f64::from(rect.x) + s.scroll_x;
        let doc_y = f64::from(rect.y) + s.scroll_y;
        let target_x = align_scroll(
            s.scroll_x,
            doc_x,
            f64::from(rect.width),
            viewport_w,
            max_x,
            inline,
        );
        let target_y = align_scroll(
            s.scroll_y,
            doc_y,
            f64::from(rect.height),
            viewport_h,
            max_y,
            block,
        );
        let viewport_changed =
            (target_x - s.scroll_x).abs() > 0.01 || (target_y - s.scroll_y).abs() > 0.01;
        if viewport_changed {
            s.scroll_x = target_x;
            s.scroll_y = target_y;
            s.page
                .layout
                .set_page_scroll(target_x as f32, target_y as f32);
            s.page.mark_mutated();
        }
        (changed, viewport_changed)
    });
    for (node_id, x, y) in changed {
        let target = wrap_node(vm, node_id);
        set_internal(vm, host, target, "__ks_scroll_left", Value::from_number(x));
        set_internal(vm, host, target, "__ks_scroll_top", Value::from_number(y));
        dispatch_element_scroll(vm, host, node_id);
    }
    if viewport_changed {
        dispatch_document_scroll(vm, host);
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
        let key = vm.private_atom("__ks_pointer_capture");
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

// ---------------------------------------------------------------------------
// Table helpers and extra element bindings
// ---------------------------------------------------------------------------

fn html_element_is(page: &WavePage, node: NodeId, tag: &str) -> bool {
    page.namespace(node).is_some_and(|ns| ns.is_html())
        && page.local_name(node).is_some_and(|name| {
            let text: &str = name.as_ref();
            text == tag
        })
}

fn arg_table_index(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> i32 {
    if args.first().is_none_or(|v| v.is_undefined()) {
        -1
    } else {
        arg_i32(vm, host, args, 0)
    }
}

fn indexed_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    nodes: &[NodeId],
) -> Result<Value, JsError> {
    let obj = make_collection_object(vm, true);
    refresh_collection(vm, host, obj, nodes, true)?;
    Ok(obj)
}

fn direct_children_with_tags(page: &WavePage, parent: NodeId, tags: &[&str]) -> Vec<NodeId> {
    page.element_children(parent)
        .into_iter()
        .filter(|&child| tags.iter().any(|tag| html_element_is(page, child, tag)))
        .collect()
}

fn section_rows_nodes(page: &WavePage, section: NodeId) -> Vec<NodeId> {
    direct_children_with_tags(page, section, &["tr"])
}

fn table_rows_nodes_with_page(page: &WavePage, table: NodeId) -> Vec<NodeId> {
    let mut head = Vec::new();
    let mut body = Vec::new();
    let mut foot = Vec::new();
    for child in page.element_children(table) {
        if html_element_is(page, child, "thead") {
            head.extend(section_rows_nodes(page, child));
        } else if html_element_is(page, child, "tfoot") {
            foot.extend(section_rows_nodes(page, child));
        } else if html_element_is(page, child, "tbody") {
            body.extend(section_rows_nodes(page, child));
        } else if html_element_is(page, child, "tr") {
            body.push(child);
        }
    }
    head.extend(body);
    head.extend(foot);
    head
}

fn table_rows_nodes(vm: &mut Vm, table: NodeId) -> Vec<NodeId> {
    let _ = vm;
    with_state(|s| table_rows_nodes_with_page(&s.page, table))
}

fn row_cells_nodes(page: &WavePage, row: NodeId) -> Vec<NodeId> {
    direct_children_with_tags(page, row, &["td", "th"])
}

fn first_direct_child(page: &WavePage, parent: NodeId, tag: &str) -> Option<NodeId> {
    direct_children_with_tags(page, parent, &[tag])
        .into_iter()
        .next()
}

fn table_caption_node(page: &WavePage, table: NodeId) -> Option<NodeId> {
    first_direct_child(page, table, "caption")
}

fn table_head_node(page: &WavePage, table: NodeId) -> Option<NodeId> {
    first_direct_child(page, table, "thead")
}

fn table_foot_node(page: &WavePage, table: NodeId) -> Option<NodeId> {
    first_direct_child(page, table, "tfoot")
}

fn create_html_element(_vm: &mut Vm, tag: &str) -> NodeId {
    with_state_mut(|s| s.page.create_element(LocalName::from(tag)))
}

fn table_thead_reference(table: NodeId) -> Option<NodeId> {
    with_state(|s| {
        let page = &s.page;
        page.element_children(table).into_iter().find(|&child| {
            !html_element_is(page, child, "caption") && !html_element_is(page, child, "colgroup")
        })
    })
}

pub(super) fn table_caption_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let caption = with_state(|s| table_caption_node(&s.page, node));
    Ok(wrap_opt(vm, caption))
}

pub(super) fn table_caption_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    if value.is_nullish() {
        table_delete_caption(vm, host, this, args)?;
        return Ok(Value::UNDEFINED);
    }
    let Some(caption) = WaveWindState::unwrap_node(vm, value) else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Value is not an HTMLTableCaptionElement.",
        ));
    };
    if !with_state(|s| html_element_is(&s.page, caption, "caption")) {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Value is not an HTMLTableCaptionElement.",
        ));
    }
    if with_state(|s| s.page.contains(caption, node)) {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "The new child element contains the parent.",
        ));
    }
    if let Some(existing) = with_state(|s| table_caption_node(&s.page, node)) {
        if existing == caption {
            return Ok(Value::UNDEFINED);
        }
        if let Some(parent) = parent_of(vm, existing) {
            let _ = dom_remove_child(vm, host, parent, existing);
        }
    }
    let reference = first_child_of(vm, node);
    dom_insert_before(vm, host, node, caption, reference)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn table_delete_caption(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(caption) = with_state(|s| table_caption_node(&s.page, node)) {
        let _ = dom_remove_child(vm, host, node, caption);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn table_create_caption(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(caption) = with_state(|s| table_caption_node(&s.page, node)) {
        return Ok(wrap_node(vm, caption));
    }
    let caption = create_html_element(vm, "caption");
    let reference = first_child_of(vm, node);
    dom_insert_before(vm, host, node, caption, reference)?;
    Ok(wrap_node(vm, caption))
}

pub(super) fn table_create_tbody(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let tbody = create_html_element(vm, "tbody");
    let last = with_state(|s| {
        direct_children_with_tags(&s.page, node, &["tbody"])
            .into_iter()
            .last()
    });
    let reference = last.and_then(|last| next_sibling_of(vm, last));
    dom_insert_before(vm, host, node, tbody, reference)?;
    Ok(wrap_node(vm, tbody))
}

pub(super) fn table_tbodies_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let bodies = with_state(|s| direct_children_with_tags(&s.page, node, &["tbody"]));
    indexed_collection(vm, host, &bodies)
}

pub(super) fn table_rows_get_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let rows = table_rows_nodes(vm, node);
    indexed_collection(vm, host, &rows)
}

pub(super) fn table_thead_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let head = with_state(|s| table_head_node(&s.page, node));
    Ok(wrap_opt(vm, head))
}

fn section_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    expected: &str,
    append_last: bool,
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    if value.is_nullish() {
        let existing = with_state(|s| {
            if expected == "thead" {
                table_head_node(&s.page, node)
            } else {
                table_foot_node(&s.page, node)
            }
        });
        if let Some(child) = existing {
            let _ = dom_remove_child(vm, host, node, child);
        }
        return Ok(Value::UNDEFINED);
    }
    let Some(section) = WaveWindState::unwrap_node(vm, value) else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Value is not an HTMLTableSectionElement.",
        ));
    };
    let is_section = with_state(|s| {
        let page = &s.page;
        ["thead", "tbody", "tfoot"]
            .iter()
            .any(|tag| html_element_is(page, section, tag))
    });
    if !is_section {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Value is not an HTMLTableSectionElement.",
        ));
    }
    let matches_tag = with_state(|s| html_element_is(&s.page, section, expected));
    if !matches_tag {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "The provided element is not the correct table section.",
        ));
    }
    if let Some(parent) = parent_of(vm, section)
        && parent != node
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "The provided element has a different parent.",
        ));
    }
    let existing = with_state(|s| {
        if expected == "thead" {
            table_head_node(&s.page, node)
        } else {
            table_foot_node(&s.page, node)
        }
    });
    if existing == Some(section) {
        return Ok(Value::UNDEFINED);
    }
    if let Some(child) = existing {
        let _ = dom_remove_child(vm, host, node, child);
    }
    let reference = if append_last {
        None
    } else {
        let ref_first = table_thead_reference(node);
        if ref_first == Some(section) {
            None
        } else {
            ref_first
        }
    };
    dom_insert_before(vm, host, node, section, reference)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn table_thead_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    section_setter(vm, host, this, args, "thead", false)
}

pub(super) fn table_tfoot_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let foot = with_state(|s| table_foot_node(&s.page, node));
    Ok(wrap_opt(vm, foot))
}

pub(super) fn table_tfoot_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    section_setter(vm, host, this, args, "tfoot", true)
}

pub(super) fn table_create_thead(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(head) = with_state(|s| table_head_node(&s.page, node)) {
        return Ok(wrap_node(vm, head));
    }
    let head = create_html_element(vm, "thead");
    let reference = table_thead_reference(node);
    dom_insert_before(vm, host, node, head, reference)?;
    Ok(wrap_node(vm, head))
}

pub(super) fn table_create_tfoot(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(foot) = with_state(|s| table_foot_node(&s.page, node)) {
        return Ok(wrap_node(vm, foot));
    }
    let foot = create_html_element(vm, "tfoot");
    dom_insert_before(vm, host, node, foot, None)?;
    Ok(wrap_node(vm, foot))
}

pub(super) fn table_delete_thead(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(head) = with_state(|s| table_head_node(&s.page, node)) {
        let _ = dom_remove_child(vm, host, node, head);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn table_delete_tfoot(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(foot) = with_state(|s| table_foot_node(&s.page, node)) {
        let _ = dom_remove_child(vm, host, node, foot);
    }
    Ok(Value::UNDEFINED)
}

fn section_parent_for_row(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    table: NodeId,
) -> Result<NodeId, JsError> {
    let last = with_state(|s| {
        direct_children_with_tags(&s.page, table, &["tbody"])
            .into_iter()
            .last()
    });
    if let Some(tbody) = last {
        return Ok(tbody);
    }
    let tbody = create_html_element(vm, "tbody");
    dom_insert_before(vm, host, table, tbody, None)?;
    Ok(tbody)
}

pub(super) fn table_insert_row(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let table = this_node(vm, this)?;
    let index = arg_table_index(vm, host, args);
    let rows = table_rows_nodes(vm, table);
    let len = rows.len() as i32;
    if index < -1 || index > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index provided is out of range.",
        ));
    }
    let row = create_html_element(vm, "tr");
    if index == -1 || index == len {
        if rows.is_empty() {
            let parent = section_parent_for_row(vm, host, table)?;
            dom_insert_before(vm, host, parent, row, None)?;
        } else {
            let last = rows[rows.len() - 1];
            let parent = parent_of(vm, last).unwrap_or(table);
            let reference = next_sibling_of(vm, last);
            dom_insert_before(vm, host, parent, row, reference)?;
        }
    } else {
        let target = rows[index as usize];
        let parent = parent_of(vm, target).unwrap_or(table);
        dom_insert_before(vm, host, parent, row, Some(target))?;
    }
    Ok(wrap_node(vm, row))
}

pub(super) fn table_delete_row(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let table = this_node(vm, this)?;
    delete_row_from(vm, host, table, args, true)
}

pub(super) fn section_rows_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let rows = with_state(|s| section_rows_nodes(&s.page, node));
    indexed_collection(vm, host, &rows)
}

pub(super) fn section_insert_row(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let section = this_node(vm, this)?;
    let index = arg_table_index(vm, host, args);
    let rows = with_state(|s| section_rows_nodes(&s.page, section));
    let len = rows.len() as i32;
    if index < -1 || index > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index provided is out of range.",
        ));
    }
    let row = create_html_element(vm, "tr");
    let reference = if index == -1 || index == len {
        rows.last().and_then(|&last| next_sibling_of(vm, last))
    } else {
        Some(rows[index as usize])
    };
    dom_insert_before(vm, host, section, row, reference)?;
    Ok(wrap_node(vm, row))
}

pub(super) fn section_delete_row(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let section = this_node(vm, this)?;
    delete_row_from(vm, host, section, args, false)
}

fn delete_row_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    container: NodeId,
    args: &[Value],
    is_table: bool,
) -> Result<Value, JsError> {
    let index = arg_table_index(vm, host, args);
    let rows = if is_table {
        table_rows_nodes(vm, container)
    } else {
        with_state(|s| section_rows_nodes(&s.page, container))
    };
    let len = rows.len() as i32;
    if index == -1 {
        if let Some(&last) = rows.last()
            && let Some(parent) = parent_of(vm, last)
        {
            let _ = dom_remove_child(vm, host, parent, last);
        }
        return Ok(Value::UNDEFINED);
    }
    if index < 0 || index >= len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index provided is out of range.",
        ));
    }
    let row = rows[index as usize];
    if let Some(parent) = parent_of(vm, row) {
        let _ = dom_remove_child(vm, host, parent, row);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn row_cells_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let cells = with_state(|s| row_cells_nodes(&s.page, node));
    indexed_collection(vm, host, &cells)
}

pub(super) fn row_insert_cell(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let row = this_node(vm, this)?;
    let index = arg_table_index(vm, host, args);
    let cells = with_state(|s| row_cells_nodes(&s.page, row));
    let len = cells.len() as i32;
    if index < -1 || index > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index provided is out of range.",
        ));
    }
    let cell = create_html_element(vm, "td");
    let reference = if index == -1 || index == len {
        None
    } else {
        Some(cells[index as usize])
    };
    dom_insert_before(vm, host, row, cell, reference)?;
    Ok(wrap_node(vm, cell))
}

pub(super) fn row_delete_cell(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let row = this_node(vm, this)?;
    let index = arg_table_index(vm, host, args);
    let cells = with_state(|s| row_cells_nodes(&s.page, row));
    let len = cells.len() as i32;
    if index == -1 {
        if let Some(&last) = cells.last() {
            let _ = dom_remove_child(vm, host, row, last);
        }
        return Ok(Value::UNDEFINED);
    }
    if index < 0 || index >= len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index provided is out of range.",
        ));
    }
    let cell = cells[index as usize];
    let _ = dom_remove_child(vm, host, row, cell);
    Ok(Value::UNDEFINED)
}

fn row_table_ancestor(page: &WavePage, row: NodeId) -> Option<NodeId> {
    if !html_element_is(page, row, "tr") {
        return None;
    }
    let parent = page.parent_node(row)?;
    if html_element_is(page, parent, "table") {
        return Some(parent);
    }
    if html_element_is(page, parent, "thead")
        || html_element_is(page, parent, "tbody")
        || html_element_is(page, parent, "tfoot")
    {
        let grand = page.parent_node(parent)?;
        if html_element_is(page, grand, "table") {
            return Some(grand);
        }
    }
    None
}

pub(super) fn row_index_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let row = this_node(vm, this)?;
    let index = with_state(|s| {
        let page = &s.page;
        let Some(table) = row_table_ancestor(page, row) else {
            return -1;
        };
        table_rows_nodes_with_page(page, table)
            .iter()
            .position(|&r| r == row)
            .map(|i| i as i32)
            .unwrap_or(-1)
    });
    Ok(Value::from_i32(index))
}

pub(super) fn row_section_row_index_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let row = this_node(vm, this)?;
    let index = with_state(|s| {
        let page = &s.page;
        if !html_element_is(page, row, "tr") {
            return -1;
        }
        let Some(parent) = page.parent_node(row) else {
            return -1;
        };
        let allowed = html_element_is(page, parent, "table")
            || html_element_is(page, parent, "thead")
            || html_element_is(page, parent, "tbody")
            || html_element_is(page, parent, "tfoot");
        if !allowed {
            return -1;
        }
        direct_children_with_tags(page, parent, &["tr"])
            .iter()
            .position(|&r| r == row)
            .map(|i| i as i32)
            .unwrap_or(-1)
    });
    Ok(Value::from_i32(index))
}

pub(super) fn cell_index_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let cell = this_node(vm, this)?;
    let index = with_state(|s| {
        let page = &s.page;
        let is_cell = html_element_is(page, cell, "td") || html_element_is(page, cell, "th");
        if !is_cell {
            return -1;
        }
        let Some(parent) = page.parent_node(cell) else {
            return -1;
        };
        if !html_element_is(page, parent, "tr") {
            return -1;
        }
        row_cells_nodes(page, parent)
            .iter()
            .position(|&c| c == cell)
            .map(|i| i as i32)
            .unwrap_or(-1)
    });
    Ok(Value::from_i32(index))
}

fn parse_html_int_prefix(raw: &str) -> Option<i64> {
    let text = raw.trim_start();
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let (negative, start) = if bytes[0] == b'-' {
        (true, 1)
    } else if bytes[0] == b'+' {
        (false, 1)
    } else {
        (false, 0)
    };
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == start {
        return None;
    }
    let value: i64 = text[start..end].parse().ok()?;
    Some(if negative { -value } else { value })
}

fn int_prop_arg(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> i32 {
    arg_i32(vm, host, args, 0)
}

pub(super) fn ol_start_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = attr_string(vm, node, "start")
        .and_then(|raw| parse_html_int_prefix(&raw))
        .map(|n| n.clamp(f64::from(i32::MIN) as i64, f64::from(i32::MAX) as i64) as i32)
        .unwrap_or(1);
    Ok(Value::from_i32(value))
}

pub(super) fn ol_start_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = int_prop_arg(vm, host, args);
    set_attr_raw(vm, node, "start", &value.to_string());
    Ok(Value::UNDEFINED)
}

pub(super) fn ol_reversed_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(if attr_bool(vm, node, "reversed") {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn ol_reversed_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let on = arg_bool(vm, args, 0);
    set_bool_attr(vm, node, "reversed", on);
    Ok(Value::UNDEFINED)
}

pub(super) fn ol_type_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(attr_reflect_get(vm, node, "type"))
}

pub(super) fn ol_type_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "type", &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn li_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = attr_string(vm, node, "value")
        .and_then(|raw| parse_html_int_prefix(&raw))
        .map(|n| n.clamp(f64::from(i32::MIN) as i64, f64::from(i32::MAX) as i64) as i32)
        .unwrap_or(0);
    Ok(Value::from_i32(value))
}

pub(super) fn li_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = int_prop_arg(vm, host, args);
    set_attr_raw(vm, node, "value", &value.to_string());
    Ok(Value::UNDEFINED)
}

pub(super) fn time_datetime_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(attr_reflect_get(vm, node, "datetime"))
}

pub(super) fn time_datetime_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "datetime", &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn template_html_for_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(attr_reflect_get(vm, node, "for"))
}

pub(super) fn template_html_for_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "for", &value);
    Ok(Value::UNDEFINED)
}

fn valid_referrer_policy(value: &str) -> bool {
    matches!(
        value,
        "" | "no-referrer"
            | "no-referrer-when-downgrade"
            | "origin"
            | "origin-when-cross-origin"
            | "same-origin"
            | "strict-origin"
            | "strict-origin-when-cross-origin"
            | "unsafe-url"
    )
}

pub(super) fn script_referrer_policy_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let raw = attr_string(vm, node, "referrerpolicy").unwrap_or_default();
    let trimmed = raw.trim().to_ascii_lowercase();
    let value = if valid_referrer_policy(&trimmed) {
        trimmed
    } else {
        String::new()
    };
    Ok(str_value(vm, &value))
}

pub(super) fn script_referrer_policy_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if arg(args, 0).is_nullish() {
        remove_attr_raw(vm, node, "referrerpolicy");
        return Ok(Value::UNDEFINED);
    }
    let raw = arg_str(vm, host, args, 0).trim().to_ascii_lowercase();
    if valid_referrer_policy(&raw) {
        set_attr_raw(vm, node, "referrerpolicy", &raw);
    } else {
        remove_attr_raw(vm, node, "referrerpolicy");
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn object_content_window_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = attr_string(vm, node, "type").unwrap_or_default();
    if ty.trim().to_ascii_lowercase().starts_with("image/") {
        return Ok(Value::NULL);
    }
    Ok(Value::NULL)
}

wind_interface! {
    pub(super) fn install_table_extras(vm, host, proto) {
        prop "caption" => (table_caption_get, table_caption_set);
        method "createCaption" => table_create_caption;
        method "deleteCaption" => table_delete_caption;
        method "createTBody" => table_create_tbody;
        readonly "tBodies" => table_tbodies_get;
        readonly "rows" => table_rows_get_ext;
        prop "tHead" => (table_thead_get, table_thead_set);
        prop "tFoot" => (table_tfoot_get, table_tfoot_set);
        method "createTHead" => table_create_thead;
        method "deleteTHead" => table_delete_thead;
        method "createTFoot" => table_create_tfoot;
        method "deleteTFoot" => table_delete_tfoot;
        method "insertRow" => table_insert_row;
        method "deleteRow" => table_delete_row;
    }
}

wind_interface! {
    pub(super) fn install_table_section_extras(vm, host, proto) {
        readonly "rows" => section_rows_get;
        method "insertRow" => section_insert_row;
        method "deleteRow" => section_delete_row;
    }
}

wind_interface! {
    pub(super) fn install_table_row_extras(vm, host, proto) {
        readonly "cells" => row_cells_get;
        method "insertCell" => row_insert_cell;
        method "deleteCell" => row_delete_cell;
        readonly "rowIndex" => row_index_get;
        readonly "sectionRowIndex" => row_section_row_index_get;
    }
}

wind_interface! {
    pub(super) fn install_table_cell_extras(vm, host, proto) {
        readonly "cellIndex" => cell_index_get;
    }
}

wind_interface! {
    pub(super) fn install_ol_extras(vm, host, proto) {
        prop "start" => (ol_start_get, ol_start_set);
        prop "reversed" => (ol_reversed_get, ol_reversed_set);
        prop "type" => (ol_type_get, ol_type_set);
    }
}

wind_interface! {
    pub(super) fn install_li_extras(vm, host, proto) {
        prop "value" => (li_value_get, li_value_set);
    }
}

wind_interface! {
    pub(super) fn install_time_extras(vm, host, proto) {
        prop "dateTime" => (time_datetime_get, time_datetime_set);
    }
}

wind_interface! {
    pub(super) fn install_template_extras(vm, host, proto) {
        prop "htmlFor" => (template_html_for_get, template_html_for_set);
    }
}

wind_interface! {
    pub(super) fn install_script_extras(vm, host, proto) {
        prop "referrerPolicy" => (
            script_referrer_policy_get,
            script_referrer_policy_set
        );
    }
}

wind_interface! {
    pub(super) fn install_object_extras(vm, host, proto) {
        readonly "contentWindow" => object_content_window_get;
        readonly "form" => super::forms::fieldset_form_get;
    }
}

pub(super) fn install_late_tag_extras(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if let Some(proto) = with_state(|s| s.protos.tag_protos.get("time").copied()) {
        install_time_extras(vm, host, proto);
    }
}

pub(super) fn install_element_extras(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let protos = with_state(|s| {
        (
            s.protos.tag_protos.get("table").copied(),
            s.protos.tag_protos.get("tbody").copied(),
            s.protos.tag_protos.get("tr").copied(),
            s.protos.tag_protos.get("td").copied(),
            s.protos.tag_protos.get("ol").copied(),
            s.protos.tag_protos.get("li").copied(),
            s.protos.tag_protos.get("time").copied(),
            s.protos.html_template,
            s.protos.html_script,
            s.protos.tag_protos.get("object").copied(),
        )
    });
    if let Some(proto) = protos.0 {
        install_table_extras(vm, host, proto);
    }
    if let Some(proto) = protos.1 {
        install_table_section_extras(vm, host, proto);
    }
    if let Some(proto) = protos.2 {
        install_table_row_extras(vm, host, proto);
    }
    if let Some(proto) = protos.3 {
        install_table_cell_extras(vm, host, proto);
    }
    if let Some(proto) = protos.4 {
        install_ol_extras(vm, host, proto);
    }
    if let Some(proto) = protos.5 {
        install_li_extras(vm, host, proto);
    }
    if let Some(proto) = protos.6 {
        install_time_extras(vm, host, proto);
    }
    if let Some(proto) = protos.7 {
        install_template_extras(vm, host, proto);
    }
    if let Some(proto) = protos.8 {
        install_script_extras(vm, host, proto);
    }
    if let Some(proto) = protos.9 {
        install_object_extras(vm, host, proto);
    }
    if let Some(global) = vm.global_object {
        let global_val = Value::from_object(global);
        if let Ok(image) = get_prop(vm, host, global_val, "Image")
            && let Some(id) = image.as_object()
        {
            let image_name = str_value(vm, "Image");
            install_data(vm, host, id, "name", image_name, false, false, true);
        }
    }
}
