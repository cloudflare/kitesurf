// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ResizeObserver, IntersectionObserver, no-op observer methods, geometry and layout flushing.

use markup5ever::LocalName;
use style::properties::{PropertyDeclarationId, PropertyId};
use wave_dom::{NodeId, NodeKind};
use wave_layout::geometry::PhysicalRect;
use wave_layout::style_extract::{BoxStyle, DisplayMode, OverflowMode, PositionKind, extract_box_style};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{Vm, get_property};

use super::common::{
    Margin, ObserverMeasurement, alloc_ordinary, alloc_plain, intersection_id, resize_id,
    serialize_margins, with_intersection_extra,
};
use crate::state::{
    WaveWindState, WorkerOutboundEvent, install_data, make_dom_rect, make_js_array, type_error,
    with_state, with_state_mut,
};
use crate::strings::intern_js_str;
use crate::traits::{WaveDocument, WaveElement, WaveGeometry, WaveNode, WavePage};

// ---------------------------------------------------------------------------
// ResizeObserver methods
// ---------------------------------------------------------------------------

pub(super) fn js_resize_observer_observe(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = resize_id(vm, this)?;
    let target_value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let target_node = WaveWindState::unwrap_node(vm, target_value)
        .ok_or_else(|| type_error("parameter 1 is not of type 'Element'"))?;
    with_state_mut(|s| {
        if let Some(entry) = s
            .observers
            .resize_observers
            .iter_mut()
            .find(|entry| entry.id == id)
            && !entry.targets.iter().any(|(node, _)| *node == target_node)
        {
            entry.targets.push((target_node, (f32::NAN, f32::NAN)));
        }
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn js_resize_observer_unobserve(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = resize_id(vm, this)?;
    let target_value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let target_node = WaveWindState::unwrap_node(vm, target_value)
        .ok_or_else(|| type_error("parameter 1 is not of type 'Element'"))?;
    with_state_mut(|s| {
        if let Some(entry) = s
            .observers
            .resize_observers
            .iter_mut()
            .find(|entry| entry.id == id)
        {
            entry.targets.retain(|(node, _)| *node != target_node);
        }
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn js_resize_observer_disconnect(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = resize_id(vm, this)?;
    with_state_mut(|s| {
        if let Some(entry) = s
            .observers
            .resize_observers
            .iter_mut()
            .find(|entry| entry.id == id)
        {
            entry.targets.clear();
        }
    });
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// IntersectionObserver methods
// ---------------------------------------------------------------------------

fn element_argument(vm: &Vm, args: &[Value], name: &str) -> Result<NodeId, JsError> {
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let node = WaveWindState::unwrap_node(vm, value).ok_or_else(|| type_error(name))?;
    let kind = with_state(|s| s.page.node_type(node));
    if kind != 1 {
        return Err(type_error(name));
    }
    Ok(node)
}

fn target_owner_is_detached(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_value: Value,
    implicit_root: bool,
) -> Result<bool, JsError> {
    if !implicit_root || target_value.is_nullish() {
        return Ok(false);
    }
    let owner_atom = vm.intern("ownerDocument");
    let owner = get_property(vm, host, target_value, owner_atom)?;
    if owner.is_nullish() {
        return Ok(false);
    }
    let view_atom = vm.intern("defaultView");
    let view = get_property(vm, host, owner, view_atom)?;
    Ok(view.is_nullish())
}

pub(super) fn js_intersection_observer_observe(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let target_value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let target_node = element_argument(vm, args, "parameter 1 is not of type 'Element'")?;
    let implicit_root = with_state(|s| {
        s.observers
            .intersection_observers
            .iter()
            .find(|entry| entry.id == id)
            .is_none_or(|entry| entry.root.is_none())
    });
    let foreign = target_owner_is_detached(vm, host, target_value, implicit_root)?;
    with_state_mut(|s| {
        let Some(entry) = s
            .observers
            .intersection_observers
            .iter_mut()
            .find(|entry| entry.id == id)
        else {
            return;
        };
        if entry.targets.iter().any(|(node, _)| *node == target_node) {
            return;
        }
        entry.targets.push((target_node, false));
    });
    with_intersection_extra(id, |extra| {
        extra
            .targets
            .entry(target_node.raw())
            .or_default()
            .foreign_document = foreign;
    });
    let global = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let atom = vm.intern("__ksHasIntersectionObservers");
    let _ = wind::vm::set_property(vm, host, global, atom, Value::TRUE, false);
    Ok(Value::UNDEFINED)
}

pub(super) fn js_intersection_observer_unobserve(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let target_node = element_argument(vm, args, "parameter 1 is not of type 'Element'")?;
    with_state_mut(|s| {
        if let Some(entry) = s
            .observers
            .intersection_observers
            .iter_mut()
            .find(|entry| entry.id == id)
        {
            entry.targets.retain(|(node, _)| *node != target_node);
        }
    });
    with_intersection_extra(id, |extra| {
        extra.targets.remove(&target_node.raw());
        extra.pending.retain(|record| record.node != target_node);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn js_intersection_observer_disconnect(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    with_state_mut(|s| {
        if let Some(entry) = s
            .observers
            .intersection_observers
            .iter_mut()
            .find(|entry| entry.id == id)
        {
            entry.targets.clear();
        }
    });
    with_intersection_extra(id, |extra| {
        extra.targets.clear();
        extra.pending.clear();
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn js_intersection_observer_take_records(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let pending = with_intersection_extra(id, |extra| std::mem::take(&mut extra.pending));
    let items = measurements_to_values(vm, host, &pending);
    Ok(make_js_array(vm, host, &items, None))
}

pub(super) fn js_intersection_root_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let root = with_state(|s| {
        s.observers
            .intersection_observers
            .iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| entry.root)
    });
    Ok(match root {
        Some(node) => with_state_mut(|s| s.wrap_node(vm, node)),
        None => Value::NULL,
    })
}

pub(super) fn js_intersection_root_margin_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let margin = with_state_mut(|s| {
        let margin = s
            .observers
            .intersection_observers
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.root_margin.as_str())
            .unwrap_or("0px 0px 0px 0px");
        intern_js_str(vm, margin)
    });
    Ok(margin)
}

pub(super) fn js_intersection_scroll_margin_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let text = with_intersection_extra(id, |extra| {
        if extra.scroll_margin_text.is_empty() {
            serialize_margins(&extra.scroll_margin)
        } else {
            extra.scroll_margin_text.clone()
        }
    });
    let text = if text.is_empty() {
        "0px 0px 0px 0px".to_owned()
    } else {
        text
    };
    Ok(intern_js_str(vm, &text))
}

pub(super) fn js_intersection_thresholds_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let items: Vec<Value> = with_state(|s| {
        s.observers
            .intersection_observers
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| {
                entry
                    .thresholds
                    .iter()
                    .copied()
                    .map(Value::from_number)
                    .collect()
            })
            .unwrap_or_else(|| vec![Value::from_number(0.0)])
    });
    let array = make_js_array(vm, host, &items, None);
    Ok(freeze_value(vm, host, array))
}

pub(super) fn js_intersection_delay_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let delay = with_intersection_extra(id, |extra| extra.delay);
    Ok(Value::from_number(delay))
}

pub(super) fn js_intersection_track_visibility_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let visible = with_intersection_extra(id, |extra| extra.track_visibility);
    Ok(if visible { Value::TRUE } else { Value::FALSE })
}

pub(super) fn js_intersection_observer_flush(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    flush_intersection_observers(vm, host);
    let active = with_state(|s| {
        s.observers
            .intersection_observers
            .iter()
            .any(|entry| !entry.targets.is_empty())
    });
    Ok(if active { Value::TRUE } else { Value::FALSE })
}

pub(super) fn js_svg_bounding_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = element_argument(vm, args, "parameter 1 is not of type 'Element'")?;
    let rect = with_state_mut(|s| {
        let WaveWindState {
            page,
            scroll_x,
            scroll_y,
            ..
        } = s;
        page.ensure_layout();
        page.layout
            .set_page_scroll(*scroll_x as f32, *scroll_y as f32);
        intersection_node_rect(page, node)
            .map(|(rect, _)| rect)
            .unwrap_or_else(zero_rect)
    });
    Ok(make_dom_rect(
        vm,
        host,
        f64::from(rect.x),
        f64::from(rect.y),
        f64::from(rect.width),
        f64::from(rect.height),
    ))
}

// ---------------------------------------------------------------------------
// PerformanceObserver / ReportingObserver no-op methods
// ---------------------------------------------------------------------------

pub(super) fn js_noop_observe(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn js_noop_disconnect(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn js_empty_take_records(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(make_js_array(vm, host, &[], None))
}

// ---------------------------------------------------------------------------
// Layout observer flushing
// ---------------------------------------------------------------------------

fn parse_length_px(text: &str) -> Option<f32> {
    let trimmed = text.trim();
    if let Some(value) = trimmed.strip_suffix("px") {
        value.trim().parse::<f32>().ok()
    } else if let Some(value) = trimmed.strip_suffix("PX") {
        value.trim().parse::<f32>().ok()
    } else {
        trimmed.parse::<f32>().ok()
    }
}

fn zero_rect() -> PhysicalRect {
    PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    }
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
        let is_svg_root = page.node_type(candidate) == 1
            && page.namespace(candidate).is_some_and(|ns| ns.is_svg())
            && node_local_name(page, candidate) == "svg";
        if is_svg_root {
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

fn node_client_rect(page: &mut WavePage, node: NodeId) -> Option<PhysicalRect> {
    page.ensure_layout();
    if let Some(rect) = svg_child_rect(page, node)
        && rect.width > 0.0
        && rect.height > 0.0
    {
        return Some(rect);
    }
    let rect = page.layout.bounding_client_rect(node);
    if let Some(rect) = rect
        && (rect.width > 0.0 || rect.height > 0.0)
    {
        return Some(rect);
    }
    rect
}

fn rect_edges(rect: PhysicalRect) -> [f32; 4] {
    [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height]
}

fn edges_rect([left, top, right, bottom]: [f32; 4]) -> PhysicalRect {
    PhysicalRect {
        x: left,
        y: top,
        width: (right - left).max(0.0),
        height: (bottom - top).max(0.0),
    }
}

fn intersect_edges(a: [f32; 4], b: [f32; 4]) -> Option<[f32; 4]> {
    let out = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    (out[0] <= out[2] && out[1] <= out[3]).then_some(out)
}

fn union_edges(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn expand_edges(edges: [f32; 4], [top, right, bottom, left]: [f32; 4]) -> [f32; 4] {
    [
        edges[0] - left,
        edges[1] - top,
        edges[2] + right,
        edges[3] + bottom,
    ]
}

fn clamp_edges(edges: [f32; 4]) -> [f32; 4] {
    [
        edges[0],
        edges[1],
        edges[2].max(edges[0]),
        edges[3].max(edges[1]),
    ]
}

fn resolve_margins(margins: &[Margin], width: f32, height: f32) -> [f32; 4] {
    std::array::from_fn(|side| {
        let margin = margins.get(side).copied().unwrap_or_default();
        let value = margin.value as f32;
        if margin.percent {
            value * if side % 2 == 0 { height } else { width } / 100.0
        } else {
            value
        }
    })
}

fn node_box_style(page: &WavePage, node: NodeId) -> Option<BoxStyle> {
    page.doc.with_computed_style(node, extract_box_style)
}

fn computed_css(page: &WavePage, node: NodeId, prop: &str) -> String {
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

fn flat_tree_parent(page: &WavePage, node: NodeId) -> Option<NodeId> {
    if let Some(slot) = page.doc.assigned_slot(node) {
        return Some(slot);
    }
    if let Some(data) = page.doc.shadow_root_data(node) {
        return Some(data.host);
    }
    let parent = page.parent_node(node)?;
    if page.doc.links(parent).map(|links| links.kind) == Some(NodeKind::ShadowRoot) {
        return page.doc.shadow_root_data(parent).map(|data| data.host);
    }
    Some(parent)
}

fn overflow_clips(style: &BoxStyle) -> (bool, bool) {
    (
        style.overflow_x != OverflowMode::Visible,
        style.overflow_y != OverflowMode::Visible,
    )
}

fn is_scroll_container(style: &BoxStyle) -> bool {
    [style.overflow_x, style.overflow_y].iter().any(|overflow| {
        matches!(
            overflow,
            OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
        )
    })
}

fn padding_edges(edges: [f32; 4], style: &BoxStyle) -> [f32; 4] {
    let [top, right, bottom, left] = style.border;
    let left_edge = edges[0] + left;
    let top_edge = edges[1] + top;
    [
        left_edge,
        top_edge,
        (edges[2] - right).max(left_edge),
        (edges[3] - bottom).max(top_edge),
    ]
}

fn node_containing_block(page: &WavePage, node: NodeId) -> Option<NodeId> {
    let position = node_box_style(page, node)
        .map(|style| style.position)
        .unwrap_or(PositionKind::Static);
    let mut current = flat_tree_parent(page, node);
    for _ in 0..4096 {
        let id = current?;
        if id == node {
            break;
        }
        let links = page.doc.links(id)?;
        if links.kind != NodeKind::Element {
            current = flat_tree_parent(page, id);
            continue;
        }
        if let Some(style) = node_box_style(page, id) {
            let establishes = match position {
                PositionKind::Fixed => style.is_fixed_cb(),
                PositionKind::Absolute => {
                    style.position != PositionKind::Static || style.is_fixed_cb()
                }
                _ => !matches!(style.display, DisplayMode::None | DisplayMode::Contents),
            };
            if establishes {
                return Some(id);
            }
        }
        current = flat_tree_parent(page, id);
    }
    None
}

fn resolve_inset_length(token: &str, basis: f32) -> Option<f32> {
    if let Some(percent) = token.strip_suffix('%') {
        let value = percent.trim().parse::<f32>().ok()?;
        Some(value * basis / 100.0)
    } else {
        parse_length_px(token)
    }
}

fn parse_inset_clip(raw: &str, border: [f32; 4]) -> Option<[f32; 4]> {
    let trimmed = raw.trim();
    let body = trimmed.strip_prefix("inset(")?.strip_suffix(')')?;
    let body = body.split(" round ").next()?.trim();
    let tokens: Vec<&str> = body
        .split_whitespace()
        .filter(|token| {
            !matches!(
                token.to_ascii_lowercase().as_str(),
                "border-box" | "padding-box" | "content-box" | "fill-box" | "stroke-box"
            )
        })
        .collect();
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let width = (border[2] - border[0]).max(0.0);
    let height = (border[3] - border[1]).max(0.0);
    let mut values = [0.0f32; 4];
    for (index, token) in tokens.iter().enumerate() {
        let basis = if index % 2 == 0 { height } else { width };
        values[index] = resolve_inset_length(token, basis)?;
    }
    let (top, right, bottom, left) = match tokens.len() {
        1 => (values[0], values[0], values[0], values[0]),
        2 => (values[0], values[1], values[0], values[1]),
        3 => (values[0], values[1], values[2], values[1]),
        _ => (values[0], values[1], values[2], values[3]),
    };
    let left_edge = border[0] + left;
    let top_edge = border[1] + top;
    Some([
        left_edge,
        top_edge,
        (border[2] - right).max(left_edge),
        (border[3] - bottom).max(top_edge),
    ])
}

fn node_clip_path_edges(
    page: &WavePage,
    node: NodeId,
    border_edges: [f32; 4],
    style: &BoxStyle,
) -> Result<Option<[f32; 4]>, ()> {
    if !style.has_clip_path() {
        return Ok(None);
    }
    let raw = computed_css(page, node, "clip-path");
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    parse_inset_clip(trimmed, border_edges).map(Some).ok_or(())
}

fn clip_target_to_containing_blocks(
    page: &mut WavePage,
    target: NodeId,
    explicit_root: Option<NodeId>,
    scroll_margin: &[Margin],
    mut rect: [f32; 4],
) -> Option<[f32; 4]> {
    let root_element = page.document_element();
    let body_propagates = root_element
        .and_then(|node| node_box_style(page, node))
        .is_some_and(|style| overflow_clips(&style) == (false, false));
    let mut node = target;
    for _ in 0..4096 {
        let Some(id) = node_containing_block(page, node) else {
            return (explicit_root.is_none()).then_some(rect);
        };
        if Some(id) == explicit_root {
            return Some(rect);
        }
        if id == node {
            break;
        }
        node = id;
        let is_body =
            flat_tree_parent(page, node) == root_element && node_local_name(page, node) == "body";
        if Some(node) == root_element || (is_body && body_propagates) {
            continue;
        }
        if page.namespace(node).is_some_and(|ns| ns.is_svg()) {
            continue;
        }
        let Some(style) = node_box_style(page, node) else {
            continue;
        };
        let (clip_x, clip_y) = overflow_clips(&style);
        let Some((border_rect, _)) = intersection_node_rect(page, node) else {
            continue;
        };
        let border_edges = rect_edges(border_rect);
        let Ok(clip_path) = node_clip_path_edges(page, node, border_edges, &style) else {
            return None;
        };
        if !clip_x && !clip_y && clip_path.is_none() {
            continue;
        }
        let padding = padding_edges(border_edges, &style);
        let scroll = is_scroll_container(&style);
        let grow = |edges: [f32; 4]| {
            if !scroll {
                return edges;
            }
            let margins = resolve_margins(
                scroll_margin,
                padding[2] - padding[0],
                padding[3] - padding[1],
            );
            expand_edges(edges, margins)
        };
        let mut clip = grow(padding);
        if !clip_x {
            clip[0] = f32::NEG_INFINITY;
            clip[2] = f32::INFINITY;
        }
        if !clip_y {
            clip[1] = f32::NEG_INFINITY;
            clip[3] = f32::INFINITY;
        }
        if let Some(shape) = clip_path {
            clip = intersect_edges(clip, grow(shape))?;
        }
        rect = intersect_edges(rect, clip)?;
    }
    (explicit_root.is_none()).then_some(rect)
}

// ---------------------------------------------------------------------------
// SVG geometry
// ---------------------------------------------------------------------------

type SvgMat = [f64; 6];
const SVG_IDENTITY: SvgMat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

#[derive(Clone, Copy)]
struct SvgViewport {
    width: f64,
    height: f64,
    css_width: f64,
    css_height: f64,
}

fn svg_mat_mul(lhs: SvgMat, rhs: SvgMat) -> SvgMat {
    [
        lhs[0] * rhs[0] + lhs[2] * rhs[1],
        lhs[1] * rhs[0] + lhs[3] * rhs[1],
        lhs[0] * rhs[2] + lhs[2] * rhs[3],
        lhs[1] * rhs[2] + lhs[3] * rhs[3],
        lhs[0] * rhs[4] + lhs[2] * rhs[5] + lhs[4],
        lhs[1] * rhs[4] + lhs[3] * rhs[5] + lhs[5],
    ]
}

fn svg_mat_point(matrix: SvgMat, x: f64, y: f64) -> (f64, f64) {
    (
        matrix[0] * x + matrix[2] * y + matrix[4],
        matrix[1] * x + matrix[3] * y + matrix[5],
    )
}

fn svg_mat_rect(matrix: SvgMat, rect: PhysicalRect) -> [f32; 4] {
    let x0 = f64::from(rect.x);
    let y0 = f64::from(rect.y);
    let corners = [
        svg_mat_point(matrix, x0, y0),
        svg_mat_point(matrix, x0 + f64::from(rect.width), y0),
        svg_mat_point(matrix, x0, y0 + f64::from(rect.height)),
        svg_mat_point(
            matrix,
            x0 + f64::from(rect.width),
            y0 + f64::from(rect.height),
        ),
    ];
    let (mut min_x, mut min_y) = corners[0];
    let (mut max_x, mut max_y) = corners[0];
    for &(x, y) in &corners[1..] {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    [min_x as f32, min_y as f32, max_x as f32, max_y as f32]
}

fn svg_inline_style_prop(page: &WavePage, node: NodeId, prop: &str) -> Option<String> {
    let style = page.get_attribute(node, &LocalName::from("style"))?.1;
    for declaration in style.split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case(prop) {
            return Some(value.trim().to_owned());
        }
    }
    None
}

fn svg_parse_number(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if let Some(value) = trimmed.strip_suffix("px") {
        return value.trim().parse::<f64>().ok();
    }
    if let Some(value) = trimmed.strip_suffix("deg") {
        return value.trim().parse::<f64>().ok();
    }
    trimmed.parse::<f64>().ok()
}

fn svg_transform_matrix(raw: &str) -> SvgMat {
    let mut result = SVG_IDENTITY;
    let bytes = raw.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        while index < bytes.len() && !bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        let name_start = index;
        while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        if index == name_start || index >= bytes.len() || bytes[index] != b'(' {
            continue;
        }
        let name = raw[name_start..index].to_ascii_lowercase();
        let args_start = index + 1;
        let Some(rel_end) = raw[args_start..].find(')') else {
            break;
        };
        let args_text = &raw[args_start..args_start + rel_end];
        index = args_start + rel_end + 1;
        let args: Vec<f64> = args_text
            .split(|ch: char| ch == ',' || ch.is_whitespace())
            .filter(|part| !part.is_empty())
            .filter_map(svg_parse_number)
            .collect();
        let op = match name.as_str() {
            "translate" => {
                let x = args.first().copied().unwrap_or(0.0);
                let y = args.get(1).copied().unwrap_or(0.0);
                [1.0, 0.0, 0.0, 1.0, x, y]
            }
            "translatex" => [
                1.0,
                0.0,
                0.0,
                1.0,
                args.first().copied().unwrap_or(0.0),
                0.0,
            ],
            "translatey" => [
                1.0,
                0.0,
                0.0,
                1.0,
                0.0,
                args.first().copied().unwrap_or(0.0),
            ],
            "scale" => {
                let x = args.first().copied().unwrap_or(1.0);
                let y = args.get(1).copied().unwrap_or(x);
                [x, 0.0, 0.0, y, 0.0, 0.0]
            }
            "matrix" if args.len() >= 6 => [args[0], args[1], args[2], args[3], args[4], args[5]],
            "matrix3d" if args.len() >= 16 => {
                [args[0], args[1], args[4], args[5], args[12], args[13]]
            }
            "rotate" => {
                let radians = args.first().copied().unwrap_or(0.0).to_radians();
                let (sin, cos) = radians.sin_cos();
                [cos, sin, -sin, cos, 0.0, 0.0]
            }
            _ => SVG_IDENTITY,
        };
        result = svg_mat_mul(result, op);
    }
    result
}

fn svg_element_transform(page: &WavePage, node: NodeId) -> SvgMat {
    let computed = computed_css(page, node, "transform");
    let raw = if !computed.trim().is_empty() && !computed.trim().eq_ignore_ascii_case("none") {
        Some(computed)
    } else {
        svg_inline_style_prop(page, node, "transform").or_else(|| {
            page.get_attribute(node, &LocalName::from("transform"))
                .map(|(_, value)| value.to_owned())
        })
    };
    raw.map(|text| svg_transform_matrix(&text))
        .unwrap_or(SVG_IDENTITY)
}

fn svg_attr_len(
    page: &WavePage,
    node: NodeId,
    name: &str,
    viewport: SvgViewport,
    horizontal: bool,
) -> Option<f64> {
    let raw = page.get_attribute(node, &LocalName::from(name))?.1.trim();
    if raw.is_empty() {
        return None;
    }
    let basis = if horizontal {
        viewport.width
    } else {
        viewport.height
    };
    let lower = raw.to_ascii_lowercase();
    if let Some(percent) = lower.strip_suffix('%') {
        let value = percent.trim().parse::<f64>().ok()?;
        return Some(value * basis / 100.0);
    }
    if let Some(value) = lower.strip_suffix("vh") {
        let number = value.trim().parse::<f64>().ok()?;
        return Some(number * viewport.css_height / 100.0);
    }
    if let Some(value) = lower.strip_suffix("vw") {
        let number = value.trim().parse::<f64>().ok()?;
        return Some(number * viewport.css_width / 100.0);
    }
    if let Some(value) = lower.strip_suffix("px") {
        return value.trim().parse::<f64>().ok();
    }
    lower.parse::<f64>().ok()
}

fn svg_attr_len_or(
    page: &WavePage,
    node: NodeId,
    name: &str,
    viewport: SvgViewport,
    horizontal: bool,
    default: f64,
) -> f64 {
    svg_attr_len(page, node, name, viewport, horizontal).unwrap_or(default)
}

fn svg_stroke_width(page: &WavePage, node: NodeId) -> f64 {
    let has_stroke = page
        .get_attribute(node, &LocalName::from("stroke"))
        .is_some_and(|(_, value)| value.trim() != "none")
        || svg_inline_style_prop(page, node, "stroke").is_some_and(|value| value != "none");
    if !has_stroke {
        return 0.0;
    }
    let attr = page
        .get_attribute(node, &LocalName::from("stroke-width"))
        .and_then(|(_, value)| svg_parse_number(value));
    let style = svg_inline_style_prop(page, node, "stroke-width")
        .and_then(|value| svg_parse_number(&value));
    attr.or(style).unwrap_or(1.0).max(0.0)
}

fn svg_local_shape_rect(
    page: &WavePage,
    node: NodeId,
    viewport: SvgViewport,
) -> Option<PhysicalRect> {
    let tag = node_local_name(page, node);
    let num =
        |name: &str, horizontal: bool| svg_attr_len_or(page, node, name, viewport, horizontal, 0.0);
    let mut rect = match tag.as_str() {
        "rect" | "image" | "use" => PhysicalRect {
            x: num("x", true) as f32,
            y: num("y", false) as f32,
            width: num("width", true) as f32,
            height: num("height", false) as f32,
        },
        "circle" => {
            let cx = num("cx", true);
            let cy = num("cy", false);
            let r = num("r", true);
            PhysicalRect {
                x: (cx - r) as f32,
                y: (cy - r) as f32,
                width: (r * 2.0) as f32,
                height: (r * 2.0) as f32,
            }
        }
        "ellipse" => {
            let cx = num("cx", true);
            let cy = num("cy", false);
            let rx = num("rx", true);
            let ry = num("ry", false);
            PhysicalRect {
                x: (cx - rx) as f32,
                y: (cy - ry) as f32,
                width: (rx * 2.0) as f32,
                height: (ry * 2.0) as f32,
            }
        }
        "line" => {
            let x1 = num("x1", true);
            let y1 = num("y1", false);
            let x2 = num("x2", true);
            let y2 = num("y2", false);
            PhysicalRect {
                x: x1.min(x2) as f32,
                y: y1.min(y2) as f32,
                width: (x1 - x2).abs() as f32,
                height: (y1 - y2).abs() as f32,
            }
        }
        _ => return None,
    };
    let stroke = svg_stroke_width(page, node) as f32;
    if stroke > 0.0 {
        let half = stroke / 2.0;
        rect = PhysicalRect {
            x: rect.x - half,
            y: rect.y - half,
            width: rect.width + stroke,
            height: rect.height + stroke,
        };
    }
    (rect.width >= 0.0 && rect.height >= 0.0).then_some(rect)
}

fn svg_skip_child(tag: &str) -> bool {
    matches!(
        tag,
        "clipPath"
            | "defs"
            | "mask"
            | "linearGradient"
            | "radialGradient"
            | "pattern"
            | "symbol"
            | "marker"
            | "filter"
            | "title"
            | "desc"
            | "metadata"
            | "style"
            | "script"
    )
}

fn svg_children_bounds(
    page: &WavePage,
    node: NodeId,
    parent_matrix: SvgMat,
    viewport: SvgViewport,
    depth: u32,
) -> Option<[f32; 4]> {
    if depth >= 32 {
        return None;
    }
    let mut bounds: Option<[f32; 4]> = None;
    for child in page.child_nodes(node) {
        if page.node_type(child) != 1 {
            continue;
        }
        let tag = node_local_name(page, child);
        if svg_skip_child(&tag) {
            continue;
        }
        let matrix = svg_mat_mul(parent_matrix, svg_element_transform(page, child));
        let edges = if tag == "svg" {
            let x = svg_attr_len_or(page, child, "x", viewport, true, 0.0);
            let y = svg_attr_len_or(page, child, "y", viewport, false, 0.0);
            let width = svg_attr_len_or(page, child, "width", viewport, true, viewport.width);
            let height = svg_attr_len_or(page, child, "height", viewport, false, viewport.height);
            Some(svg_mat_rect(
                matrix,
                PhysicalRect {
                    x: x as f32,
                    y: y as f32,
                    width: width as f32,
                    height: height as f32,
                },
            ))
        } else if tag == "g" {
            svg_children_bounds(page, child, matrix, viewport, depth + 1)
        } else if let Some(local) = svg_local_shape_rect(page, child, viewport) {
            Some(svg_mat_rect(matrix, local))
        } else {
            svg_children_bounds(page, child, matrix, viewport, depth + 1)
        };
        if let Some(edges) = edges {
            bounds = Some(match bounds {
                Some(current) => union_edges(current, edges),
                None => edges,
            });
        }
    }
    bounds
}

fn svg_clip_path_edges(
    page: &WavePage,
    node: NodeId,
    element_matrix: SvgMat,
    viewport: SvgViewport,
) -> Option<[f32; 4]> {
    let raw = svg_inline_style_prop(page, node, "clip-path").or_else(|| {
        page.get_attribute(node, &LocalName::from("clip-path"))
            .map(|(_, value)| value.to_owned())
    })?;
    let start = raw.find("url(")? + 4;
    let end = raw[start..].find(')')? + start;
    let reference = raw[start..end]
        .trim()
        .trim_matches(|ch| ch == '"' || ch == '\'');
    let id = reference.strip_prefix('#')?;
    let clip_node = page.doc.get_element_by_id(id)?;
    svg_children_bounds(page, clip_node, element_matrix, viewport, 0)
}

fn svg_outer_root(page: &WavePage, target: NodeId) -> Option<(NodeId, Vec<NodeId>)> {
    let mut chain = Vec::new();
    let mut current = Some(target);
    while let Some(id) = current {
        chain.push(id);
        current = page.parent_node(id);
    }
    let root_pos = chain.iter().rposition(|&id| {
        page.node_type(id) == 1
            && page.namespace(id).is_some_and(|ns| ns.is_svg())
            && node_local_name(page, id) == "svg"
            && page
                .layout
                .bounding_client_rect(id)
                .is_some_and(|rect| rect.width > 0.0 || rect.height > 0.0)
    })?;
    let outer = chain[root_pos];
    if outer == target {
        return None;
    }
    let mut path: Vec<NodeId> = chain[..=root_pos].to_vec();
    path.reverse();
    Some((outer, path))
}

fn svg_root_matrix(page: &WavePage, root: NodeId) -> Option<(SvgMat, SvgViewport, [f32; 4])> {
    let rect = page.layout.bounding_client_rect(root)?;
    let style = node_box_style(page, root);
    let border = style.as_ref().map(|style| style.border).unwrap_or([0.0; 4]);
    let padding = style
        .as_ref()
        .map(|style| {
            let basis = rect.width.max(0.0);
            style.padding().map(|value| value.resolve(basis))
        })
        .unwrap_or([0.0; 4]);
    let content_x = rect.x + border[3] + padding[3];
    let content_y = rect.y + border[0] + padding[0];
    let content_w = (rect.width - border[1] - border[3] - padding[1] - padding[3]).max(0.0);
    let content_h = (rect.height - border[0] - border[2] - padding[0] - padding[2]).max(0.0);
    let viewport = page.doc.viewport();
    let (user_w, user_h, matrix) = if let Some((vx, vy, vw, vh)) = svg_view_box(page, root) {
        let sx = f64::from(content_w) / vw;
        let sy = f64::from(content_h) / vh;
        (
            vw,
            vh,
            [
                sx,
                0.0,
                0.0,
                sy,
                f64::from(content_x) - vx * sx,
                f64::from(content_y) - vy * sy,
            ],
        )
    } else {
        (
            f64::from(content_w),
            f64::from(content_h),
            [
                1.0,
                0.0,
                0.0,
                1.0,
                f64::from(content_x),
                f64::from(content_y),
            ],
        )
    };
    let clip = [
        content_x,
        content_y,
        content_x + content_w,
        content_y + content_h,
    ];
    let svg_viewport = SvgViewport {
        width: user_w,
        height: user_h,
        css_width: f64::from(viewport.width),
        css_height: f64::from(viewport.height),
    };
    Some((matrix, svg_viewport, clip))
}

fn svg_apply_clip(clip: Option<[f32; 4]>, extra: [f32; 4]) -> Option<[f32; 4]> {
    match clip {
        Some(current) => intersect_edges(current, extra),
        None => Some(extra),
    }
}

fn svg_measure(page: &mut WavePage, target: NodeId) -> Option<(PhysicalRect, Option<[f32; 4]>)> {
    let (root, path) = svg_outer_root(page, target)?;
    let (root_matrix, mut viewport, root_clip) = svg_root_matrix(page, root)?;
    let mut matrix = root_matrix;
    let mut clip = Some(root_clip);
    let mut target_edges = None;
    for &node in path.iter().skip(1) {
        let tag = node_local_name(page, node);
        let transform = svg_element_transform(page, node);
        let element_matrix = svg_mat_mul(matrix, transform);
        let mut child_matrix = element_matrix;
        let mut child_viewport = viewport;
        let mut svg_viewport_edges = None;
        if tag == "svg" {
            let x = svg_attr_len_or(page, node, "x", viewport, true, 0.0);
            let y = svg_attr_len_or(page, node, "y", viewport, false, 0.0);
            let width = svg_attr_len_or(page, node, "width", viewport, true, viewport.width);
            let height = svg_attr_len_or(page, node, "height", viewport, false, viewport.height);
            let edges = svg_mat_rect(
                matrix,
                PhysicalRect {
                    x: x as f32,
                    y: y as f32,
                    width: width as f32,
                    height: height as f32,
                },
            );
            svg_viewport_edges = Some(edges);
            if node != target {
                clip = Some(svg_apply_clip(clip, edges)?);
            }
            let (vx, vy, vw, vh) =
                svg_view_box(page, node).unwrap_or((0.0, 0.0, width.max(1.0), height.max(1.0)));
            let sx = if vw > 0.0 { width / vw } else { 1.0 };
            let sy = if vh > 0.0 { height / vh } else { 1.0 };
            let placement = svg_mat_mul(matrix, [1.0, 0.0, 0.0, 1.0, x, y]);
            let view_box_matrix = [sx, 0.0, 0.0, sy, -vx * sx, -vy * sy];
            child_matrix = svg_mat_mul(placement, view_box_matrix);
            child_viewport = SvgViewport {
                width: vw,
                height: vh,
                ..viewport
            };
        }
        if let Some(shape_clip) = svg_clip_path_edges(page, node, element_matrix, viewport) {
            clip = Some(svg_apply_clip(clip, shape_clip)?);
        }
        if node == target {
            let edges = if let Some(edges) = svg_viewport_edges {
                edges
            } else if tag == "g" {
                svg_children_bounds(page, node, element_matrix, viewport, 0)?
            } else {
                let local = svg_local_shape_rect(page, node, viewport)?;
                svg_mat_rect(element_matrix, local)
            };
            target_edges = Some(edges);
            break;
        }
        matrix = child_matrix;
        viewport = child_viewport;
    }
    let edges = target_edges?;
    Some((edges_rect(edges), clip))
}

fn intersection_node_rect(
    page: &mut WavePage,
    node: NodeId,
) -> Option<(PhysicalRect, Option<[f32; 4]>)> {
    page.ensure_layout();
    let is_svg = page.namespace(node).is_some_and(|ns| ns.is_svg());
    if is_svg && let Some(result) = svg_measure(page, node) {
        return Some(result);
    }
    let rect = page.layout.bounding_client_rect(node)?;
    Some((rect, None))
}

// ---------------------------------------------------------------------------
// Intersection measurement and occlusion
// ---------------------------------------------------------------------------

fn update_crossed(
    previous: Option<&ObserverMeasurement>,
    current: &ObserverMeasurement,
    thresholds: &[f64],
    track_visibility: bool,
) -> bool {
    let Some(previous) = previous else {
        return true;
    };
    if previous.is_intersecting != current.is_intersecting {
        return true;
    }
    if track_visibility && previous.is_visible != current.is_visible {
        return true;
    }
    thresholds.iter().any(|&threshold| {
        let before = previous.ratio >= threshold;
        let after = current.ratio >= threshold;
        before != after
    })
}

fn root_geometry(
    page: &mut WavePage,
    root: Option<NodeId>,
    root_margin: &[Margin],
    scroll_margin: &[Margin],
) -> (bool, Option<[f32; 4]>, Option<[f32; 4]>) {
    let implicit = root.is_none_or(|node| page.node_type(node) == 9);
    if implicit {
        let viewport = page.doc.viewport();
        let width = viewport.width;
        let height = viewport.height;
        let raw = [0.0, 0.0, width, height];
        let margins = resolve_margins(root_margin, width, height);
        let expanded = clamp_edges(expand_edges(raw, margins));
        let clip_margins = resolve_margins(scroll_margin, width, height);
        let clip = clamp_edges(expand_edges(expanded, clip_margins));
        return (true, Some(expanded), Some(clip));
    }
    let Some(root_node) = root else {
        return (false, None, None);
    };
    let Some((root_rect, _)) = intersection_node_rect(page, root_node) else {
        return (false, None, None);
    };
    let edges = rect_edges(root_rect);
    let root_box = node_box_style(page, root_node)
        .map(|style| {
            let table = matches!(style.display, DisplayMode::Table | DisplayMode::InlineTable);
            if table || overflow_clips(&style) == (false, false) {
                edges
            } else {
                padding_edges(edges, &style)
            }
        })
        .unwrap_or(edges);
    let width = (root_box[2] - root_box[0]).max(0.0);
    let height = (root_box[3] - root_box[1]).max(0.0);
    let margins = resolve_margins(root_margin, width, height);
    let expanded = clamp_edges(expand_edges(root_box, margins));
    (false, Some(expanded), Some(expanded))
}

fn has_visible_paint(page: &WavePage, node: NodeId, style: &BoxStyle) -> bool {
    if matches!(style.display, DisplayMode::None | DisplayMode::Contents)
        || style.visibility_hidden()
        || style.opacity() <= 0.0
    {
        return false;
    }
    let shadow = computed_css(page, node, "box-shadow");
    if !shadow.trim().is_empty() && !shadow.trim().eq_ignore_ascii_case("none") {
        return true;
    }
    let filter = computed_css(page, node, "filter");
    if !filter.trim().is_empty() && !filter.trim().eq_ignore_ascii_case("none") {
        return true;
    }
    if style.border.iter().any(|&width| width > 0.0) {
        return true;
    }
    let background = computed_css(page, node, "background-color");
    let trimmed = background.trim();
    if !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("transparent")
        && !trimmed.eq_ignore_ascii_case("rgba(0, 0, 0, 0)")
    {
        return true;
    }
    let image = computed_css(page, node, "background-image");
    if !image.trim().is_empty() && !image.trim().eq_ignore_ascii_case("none") {
        return true;
    }
    matches!(
        node_local_name(page, node).as_str(),
        "img" | "canvas" | "video" | "iframe" | "input" | "button" | "textarea" | "select"
    )
}

fn expand_blur_edges(edges: [f32; 4], radius: f32) -> [f32; 4] {
    if radius <= 0.0 {
        return edges;
    }
    let spread = radius * 3.0;
    [
        edges[0] - spread,
        edges[1] - spread,
        edges[2] + spread,
        edges[3] + spread,
    ]
}

fn first_shadow_text(raw: &str) -> &str {
    let mut depth = 0i32;
    for (index, ch) in raw.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => return raw[..index].trim(),
            _ => {}
        }
    }
    raw.trim()
}

fn parse_box_shadow_edges(edges: [f32; 4], raw: &str) -> [f32; 4] {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return edges;
    }
    let shadow = first_shadow_text(trimmed);
    let mut numbers = Vec::new();
    let mut depth = 0i32;
    let mut token = String::new();
    let flush = |token: &mut String, depth: i32, numbers: &mut Vec<f32>| {
        if depth != 0 || token.is_empty() {
            token.clear();
            return;
        }
        if let Some(value) = parse_length_px(token.as_str()) {
            numbers.push(value);
        }
        token.clear();
    };
    for ch in shadow.chars() {
        if ch == '(' {
            flush(&mut token, 0, &mut numbers);
            depth += 1;
        } else if ch == ')' {
            token.clear();
            depth = (depth - 1).max(0);
        } else if depth > 0 {
            continue;
        } else if ch.is_whitespace() || ch == ',' {
            flush(&mut token, 0, &mut numbers);
        } else {
            token.push(ch);
        }
    }
    flush(&mut token, depth, &mut numbers);
    if numbers.is_empty() {
        return edges;
    }
    let offset_x = numbers[0];
    let offset_y = numbers.get(1).copied().unwrap_or(0.0);
    let blur = numbers.get(2).copied().unwrap_or(0.0).max(0.0);
    let spread = numbers.get(3).copied().unwrap_or(0.0);
    let mut shadow_edges = [
        edges[0] - spread + offset_x,
        edges[1] - spread + offset_y,
        edges[2] + spread + offset_x,
        edges[3] + spread + offset_y,
    ];
    shadow_edges = expand_blur_edges(shadow_edges, blur);
    union_edges(edges, shadow_edges)
}

fn candidate_extent_edges(
    page: &WavePage,
    node: NodeId,
    _style: &BoxStyle,
    base: [f32; 4],
) -> [f32; 4] {
    let mut edges = base;
    let shadow = computed_css(page, node, "box-shadow");
    edges = parse_box_shadow_edges(edges, &shadow);
    let filter = computed_css(page, node, "filter");
    if let Some(index) = filter.find("blur(") {
        let rest = &filter[index + 5..];
        let end = rest.find(')').unwrap_or(rest.len());
        if let Some(radius) = svg_parse_number(&rest[..end]).filter(|value| *value > 0.0) {
            edges = expand_blur_edges(edges, radius as f32);
        }
    }
    edges
}

fn element_preorder(page: &WavePage) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![page.document_root()];
    while let Some(node) = stack.pop() {
        if page.node_type(node) == 1 {
            out.push(node);
        }
        let children = page.child_nodes(node);
        for child in children.into_iter().rev() {
            if page.node_type(child) == 1 {
                stack.push(child);
            }
        }
    }
    out
}

fn transform_max_z(page: &WavePage, node: NodeId, rect: PhysicalRect) -> f64 {
    let raw = computed_css(page, node, "transform");
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return 0.0;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("matrix3d(") {
        return 0.0;
    }
    let Some(start) = trimmed.find('(') else {
        return 0.0;
    };
    let Some(end) = trimmed.rfind(')') else {
        return 0.0;
    };
    let numbers: Vec<f64> = trimmed[start + 1..end]
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<f64>().ok())
        .collect();
    if numbers.len() < 16 {
        return 0.0;
    }
    let half_w = f64::from(rect.width.max(0.0)) / 2.0;
    let half_h = f64::from(rect.height.max(0.0)) / 2.0;
    numbers[14] + numbers[2].abs() * half_w + numbers[6].abs() * half_h
}

fn is_occluded(page: &mut WavePage, target: NodeId, intersection: [f32; 4]) -> bool {
    let order = element_preorder(page);
    let Some(target_index) = order.iter().position(|&node| node == target) else {
        return false;
    };
    let target_z = transform_max_z(page, target, edges_rect(intersection));
    for (index, &candidate) in order.iter().enumerate() {
        if candidate == target
            || page.contains(target, candidate)
            || page.contains(candidate, target)
        {
            continue;
        }
        let Some(style) = node_box_style(page, candidate) else {
            continue;
        };
        if !has_visible_paint(page, candidate, &style) {
            continue;
        }
        let Some((rect, _)) = intersection_node_rect(page, candidate) else {
            continue;
        };
        if index < target_index && transform_max_z(page, candidate, rect) <= target_z + 0.01 {
            continue;
        }
        let extent = candidate_extent_edges(page, candidate, &style, rect_edges(rect));
        if intersect_edges(extent, intersection)
            .is_some_and(|edges| edges[2] > edges[0] && edges[3] > edges[1])
        {
            return true;
        }
    }
    false
}

fn no_intersection_measurement(
    target: NodeId,
    time: f64,
    root_bounds_edges: Option<[f32; 4]>,
    target_rect: PhysicalRect,
) -> ObserverMeasurement {
    ObserverMeasurement {
        node: target,
        time,
        root_bounds: root_bounds_edges.map(edges_rect),
        bounding: target_rect,
        intersection: zero_rect(),
        is_intersecting: false,
        ratio: 0.0,
        is_visible: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn measure_target(
    page: &mut WavePage,
    target: NodeId,
    root: Option<NodeId>,
    root_margin: &[Margin],
    scroll_margin: &[Margin],
    thresholds: &[f64],
    track_visibility: bool,
    time: f64,
) -> ObserverMeasurement {
    let Some((target_rect, intrinsic_clip)) = intersection_node_rect(page, target) else {
        return ObserverMeasurement {
            node: target,
            time,
            root_bounds: Some(zero_rect()),
            bounding: zero_rect(),
            intersection: zero_rect(),
            is_intersecting: false,
            ratio: 0.0,
            is_visible: false,
        };
    };
    let (implicit, root_bounds_edges, root_clip) =
        root_geometry(page, root, root_margin, scroll_margin);
    let boundary = if implicit { None } else { root };
    let mut clip_edges = rect_edges(target_rect);
    if let Some(intrinsic) = intrinsic_clip {
        let Some(edges) = intersect_edges(clip_edges, intrinsic) else {
            return no_intersection_measurement(target, time, root_bounds_edges, target_rect);
        };
        clip_edges = edges;
    }
    if let Some(style) = node_box_style(page, target) {
        match node_clip_path_edges(page, target, rect_edges(target_rect), &style) {
            Ok(None) => {}
            Ok(Some(shape)) => {
                let Some(edges) = intersect_edges(clip_edges, shape) else {
                    return no_intersection_measurement(
                        target,
                        time,
                        root_bounds_edges,
                        target_rect,
                    );
                };
                clip_edges = edges;
            }
            Err(()) => {
                return no_intersection_measurement(target, time, root_bounds_edges, target_rect);
            }
        }
    }
    let clipped = if root == Some(target) {
        None
    } else {
        clip_target_to_containing_blocks(page, target, boundary, scroll_margin, clip_edges)
    };
    let intersection_edges = clipped
        .zip(root_clip)
        .and_then(|(edges, root_clip)| intersect_edges(edges, root_clip));
    let target_area =
        f64::from(target_rect.width.max(0.0)) * f64::from(target_rect.height.max(0.0));
    let (intersection_rect, ratio, raw_intersecting) = match intersection_edges {
        Some(edges) => {
            let area = f64::from((edges[2] - edges[0]).max(0.0))
                * f64::from((edges[3] - edges[1]).max(0.0));
            let ratio = if target_area <= 0.0 {
                1.0
            } else {
                (area / target_area).min(1.0)
            };
            (edges_rect(edges), ratio, true)
        }
        None => (zero_rect(), 0.0, false),
    };
    let threshold = thresholds.first().copied().unwrap_or(0.0);
    let is_intersecting = raw_intersecting && ratio >= threshold;
    let is_visible = track_visibility
        && is_intersecting
        && !is_occluded(page, target, rect_edges(intersection_rect));
    ObserverMeasurement {
        node: target,
        time,
        root_bounds: root_bounds_edges.map(edges_rect),
        bounding: target_rect,
        intersection: intersection_rect,
        is_intersecting,
        ratio,
        is_visible,
    }
}

fn make_size_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    inline_size: f64,
    block_size: f64,
) -> Value {
    let size = alloc_plain(vm);
    install_data(
        vm,
        host,
        size,
        "inlineSize",
        Value::from_number(inline_size),
        true,
        true,
        true,
    );
    install_data(
        vm,
        host,
        size,
        "blockSize",
        Value::from_number(block_size),
        true,
        true,
        true,
    );
    make_js_array(vm, host, &[Value::from_object(size)], None)
}

/// Queues a worker no-op so the host awaits one turn before answering a binding call.
fn yield_for_binding_delivery() {
    with_state_mut(|s| {
        if s.binding_calls.is_empty() || !s.worker_events.is_empty() {
            return;
        }
        s.worker_events
            .push(WorkerOutboundEvent::Terminate { worker_id: 1 });
    });
}

pub fn flush_layout_observers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let base = vm.enter_host_roots();
    yield_for_binding_delivery();
    flush_resize_observers(vm, host);
    flush_intersection_observers(vm, host);
    vm.exit_host_roots(base);
}

fn flush_resize_observers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    struct Delivery {
        callback: Value,
        observer_obj: Value,
        entries: Vec<(NodeId, PhysicalRect)>,
    }

    let deliveries = with_state_mut(|s| {
        let WaveWindState {
            page, observers, ..
        } = s;
        if !observers
            .resize_observers
            .iter()
            .any(|entry| !entry.targets.is_empty())
        {
            return Vec::new();
        }
        page.ensure_layout();
        let mut deliveries = Vec::new();
        for entry in observers.resize_observers.iter_mut() {
            if entry.targets.is_empty() {
                continue;
            }
            let mut changed = Vec::new();
            for (node, last) in entry.targets.iter_mut() {
                let rect = node_client_rect(&mut *page, *node).unwrap_or_else(zero_rect);
                if last.0 != rect.width || last.1 != rect.height {
                    *last = (rect.width, rect.height);
                    changed.push((*node, rect));
                }
            }
            if !changed.is_empty() {
                deliveries.push(Delivery {
                    callback: entry.callback,
                    observer_obj: entry.observer_obj,
                    entries: changed,
                });
            }
        }
        deliveries
    });

    for delivery in deliveries {
        let mut items = Vec::with_capacity(delivery.entries.len());
        for (node, rect) in delivery.entries {
            let obj = alloc_plain(vm);
            let target = with_state_mut(|s| s.wrap_node(vm, node));
            install_data(vm, host, obj, "target", target, true, true, true);
            let content_rect = make_dom_rect(
                vm,
                host,
                rect.x as f64,
                rect.y as f64,
                rect.width as f64,
                rect.height as f64,
            );
            install_data(vm, host, obj, "contentRect", content_rect, true, true, true);
            let width = rect.width as f64;
            let height = rect.height as f64;
            let border_box = make_size_array(vm, host, width, height);
            let content_box = make_size_array(vm, host, width, height);
            let device_box = make_size_array(vm, host, width, height);
            install_data(vm, host, obj, "borderBoxSize", border_box, true, true, true);
            install_data(
                vm,
                host,
                obj,
                "contentBoxSize",
                content_box,
                true,
                true,
                true,
            );
            install_data(
                vm,
                host,
                obj,
                "devicePixelContentBoxSize",
                device_box,
                true,
                true,
                true,
            );
            items.push(Value::from_object(obj));
        }
        let entries = make_js_array(vm, host, &items, None);
        let _ = vm.call_value(
            delivery.callback,
            delivery.observer_obj,
            &[entries, delivery.observer_obj],
            host,
        );
    }
}

fn rect_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, rect: PhysicalRect) -> Value {
    make_dom_rect(
        vm,
        host,
        f64::from(rect.x),
        f64::from(rect.y),
        f64::from(rect.width),
        f64::from(rect.height),
    )
}

fn measurements_to_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    records: &[ObserverMeasurement],
) -> Vec<Value> {
    let entry_proto = with_state(|s| s.protos.intersection_observer_entry);
    let mut items = Vec::with_capacity(records.len());
    for record in records {
        let obj = alloc_ordinary(vm, entry_proto);
        let target = with_state_mut(|s| s.wrap_node(vm, record.node));
        install_data(vm, host, obj, "target", target, true, true, true);
        let bounding = rect_value(vm, host, record.bounding);
        install_data(
            vm,
            host,
            obj,
            "boundingClientRect",
            bounding,
            true,
            true,
            true,
        );
        let intersection = rect_value(vm, host, record.intersection);
        install_data(
            vm,
            host,
            obj,
            "intersectionRect",
            intersection,
            true,
            true,
            true,
        );
        let root_bounds = record
            .root_bounds
            .map(|rect| rect_value(vm, host, rect))
            .unwrap_or(Value::NULL);
        install_data(vm, host, obj, "rootBounds", root_bounds, true, true, true);
        install_data(
            vm,
            host,
            obj,
            "isIntersecting",
            if record.is_intersecting {
                Value::TRUE
            } else {
                Value::FALSE
            },
            true,
            true,
            true,
        );
        install_data(
            vm,
            host,
            obj,
            "isVisible",
            if record.is_visible {
                Value::TRUE
            } else {
                Value::FALSE
            },
            true,
            true,
            true,
        );
        install_data(
            vm,
            host,
            obj,
            "intersectionRatio",
            Value::from_number(record.ratio),
            true,
            true,
            true,
        );
        install_data(
            vm,
            host,
            obj,
            "time",
            Value::from_number(record.time),
            true,
            true,
            true,
        );
        items.push(Value::from_object(obj));
    }
    items
}

fn freeze_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Value {
    let global = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let object_atom = vm.intern("Object");
    let Ok(object_ctor) = get_property(vm, host, global, object_atom) else {
        return value;
    };
    if !object_ctor.is_object() {
        return value;
    }
    let freeze_atom = vm.intern("freeze");
    let Ok(freeze) = get_property(vm, host, object_ctor, freeze_atom) else {
        return value;
    };
    if !wind::vm::is_callable(vm, freeze) {
        return value;
    }
    vm.call_value(freeze, object_ctor, &[value], host)
        .unwrap_or(value)
}

fn flush_intersection_observers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    struct Job {
        callback: Value,
        observer_obj: Value,
        records: Vec<ObserverMeasurement>,
    }

    crate::web_apis::tick_animations();
    let jobs: Vec<Job> = with_state_mut(|s| {
        let WaveWindState {
            page,
            observers,
            timers,
            scroll_x,
            scroll_y,
            ..
        } = s;
        if observers
            .intersection_observers
            .iter()
            .all(|entry| entry.targets.is_empty())
        {
            return Vec::new();
        }
        page.ensure_layout();
        page.layout
            .set_page_scroll(*scroll_x as f32, *scroll_y as f32);
        let mut jobs = Vec::new();
        for entry in observers.intersection_observers.iter() {
            if entry.targets.is_empty() {
                continue;
            }
            let targets: Vec<NodeId> = entry.targets.iter().map(|(node, _)| *node).collect();
            let root = entry.root;
            let thresholds = entry.thresholds.clone();
            let id = entry.id;
            with_intersection_extra(id, |extra| {
                let root_margin = extra.root_margin.clone();
                let scroll_margin = extra.scroll_margin.clone();
                let delay = extra.delay;
                let track_visibility = extra.track_visibility;
                for target in targets {
                    let skip = {
                        let state = extra.targets.entry(target.raw()).or_default();
                        let connected = page.is_connected(target);
                        if connected {
                            state.foreign_document = false;
                        }
                        !connected && state.foreign_document
                    };
                    if skip {
                        continue;
                    }
                    timers.now_ms += 0.005;
                    let measurement = measure_target(
                        page,
                        target,
                        root,
                        &root_margin,
                        &scroll_margin,
                        &thresholds,
                        track_visibility,
                        timers.now_ms,
                    );
                    let previous_time = extra
                        .targets
                        .get(&target.raw())
                        .and_then(|state| state.measurement.as_ref())
                        .map(|measurement| measurement.time);
                    if let Some(previous_time) = previous_time
                        && delay > 0.0
                        && measurement.time - previous_time < delay
                    {
                        continue;
                    }
                    let crossed = {
                        let state = extra.targets.entry(target.raw()).or_default();
                        let crossed = update_crossed(
                            state.measurement.as_ref(),
                            &measurement,
                            &thresholds,
                            track_visibility,
                        );
                        state.measurement = Some(measurement);
                        crossed
                    };
                    if crossed {
                        extra.pending.push(measurement);
                    }
                }
            });
            let records = with_intersection_extra(id, |extra| std::mem::take(&mut extra.pending));
            if !records.is_empty() {
                jobs.push(Job {
                    callback: entry.callback,
                    observer_obj: entry.observer_obj,
                    records,
                });
            }
        }
        jobs
    });

    for job in jobs {
        let items = measurements_to_values(vm, host, &job.records);
        let array = make_js_array(vm, host, &items, None);
        let _ = vm.call_value(
            job.callback,
            job.observer_obj,
            &[array, job.observer_obj],
            host,
        );
    }
}
