// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ResizeObserver, IntersectionObserver, no-op observer methods, geometry and layout flushing.

use markup5ever::LocalName;
use wave_dom::NodeId;
use wave_layout::geometry::PhysicalRect;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use super::common::{alloc_ordinary, alloc_plain, intersection_id, resize_id};
use crate::state::{
    WaveWindState, WorkerOutboundEvent, install_data, make_dom_rect, make_js_array, type_error,
    with_state, with_state_mut,
};
use crate::strings::intern_js_str;
use crate::traits::{WaveElement, WaveGeometry, WaveNode, WavePage};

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

pub(super) fn js_intersection_observer_observe(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let target_value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let target_node = WaveWindState::unwrap_node(vm, target_value)
        .ok_or_else(|| type_error("parameter 1 is not of type 'Element'"))?;
    with_state_mut(|s| {
        let WaveWindState {
            page, observers, ..
        } = s;
        let Some(entry) = observers
            .intersection_observers
            .iter_mut()
            .find(|entry| entry.id == id)
        else {
            return;
        };
        if entry.targets.iter().any(|(node, _)| *node == target_node) {
            return;
        }
        let current =
            intersection_geometry(&mut *page, target_node, entry.root, &entry.root_margin).3;
        entry.targets.push((target_node, !current));
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn js_intersection_observer_unobserve(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = intersection_id(vm, this)?;
    let target_value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let target_node = WaveWindState::unwrap_node(vm, target_value)
        .ok_or_else(|| type_error("parameter 1 is not of type 'Element'"))?;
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
    Ok(Value::UNDEFINED)
}

pub(super) fn js_intersection_observer_take_records(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = intersection_id(vm, this)?;
    Ok(make_js_array(vm, host, &[], None))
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
            .unwrap_or("0px");
        intern_js_str(vm, margin)
    });
    Ok(margin)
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
    Ok(make_js_array(vm, host, &items, None))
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

/// Returns `(top, right, bottom, left)` in pixels.
fn parse_root_margin(margin: &str) -> (f32, f32, f32, f32) {
    let mut values = [0.0f32; 4];
    let mut count = 0usize;
    for value in margin.split_ascii_whitespace().filter_map(parse_length_px) {
        if count < 4 {
            values[count] = value;
            count += 1;
        } else {
            count = 5;
            break;
        }
    }
    match count {
        1 => (values[0], values[0], values[0], values[0]),
        2 => (values[0], values[1], values[0], values[1]),
        3 => (values[0], values[1], values[2], values[1]),
        4 => (values[0], values[1], values[2], values[3]),
        _ => (0.0, 0.0, 0.0, 0.0),
    }
}

fn intersect_rects(a: PhysicalRect, b: PhysicalRect) -> Option<PhysicalRect> {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.width).min(b.x + b.width);
    let y2 = (a.y + a.height).min(b.y + b.height);
    if x1 <= x2 && y1 <= y2 {
        Some(PhysicalRect {
            x: x1,
            y: y1,
            width: x2 - x1,
            height: y2 - y1,
        })
    } else {
        None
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

fn compute_root_bounds(
    page: &mut WavePage,
    root: Option<NodeId>,
    root_margin: &str,
) -> PhysicalRect {
    let (viewport_width, viewport_height) = {
        let viewport = page.doc.viewport();
        (viewport.width, viewport.height)
    };
    let root_rect = match root {
        Some(root_node) => node_client_rect(page, root_node).unwrap_or_else(zero_rect),
        None => PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: viewport_width,
            height: viewport_height,
        },
    };
    let (top, right, bottom, left) = parse_root_margin(root_margin);
    PhysicalRect {
        x: root_rect.x - left,
        y: root_rect.y - top,
        width: root_rect.width + left + right,
        height: root_rect.height + top + bottom,
    }
}

/// Computes `(target_rect, intersection_rect, is_intersecting, ratio)` for fixed root bounds.
fn intersection_geometry_from_bounds(
    page: &mut WavePage,
    node: NodeId,
    root_bounds: PhysicalRect,
) -> (PhysicalRect, PhysicalRect, bool, f64) {
    let Some(target_rect) = node_client_rect(page, node) else {
        return (zero_rect(), zero_rect(), false, 0.0);
    };
    let Some(intersection) = intersect_rects(target_rect, root_bounds) else {
        return (target_rect, zero_rect(), false, 0.0);
    };
    let area = (target_rect.width.max(0.0) * target_rect.height.max(0.0)) as f64;
    let intersection_area = (intersection.width.max(0.0) * intersection.height.max(0.0)) as f64;
    let ratio = if area > 0.0 {
        (intersection_area / area).clamp(0.0, 1.0)
    } else {
        1.0
    };
    (target_rect, intersection, true, ratio)
}

/// Computes `(target_rect, intersection_rect, root_bounds, is_intersecting, ratio)`.
fn intersection_geometry(
    page: &mut WavePage,
    node: NodeId,
    root: Option<NodeId>,
    root_margin: &str,
) -> (PhysicalRect, PhysicalRect, PhysicalRect, bool, f64) {
    let root_bounds = compute_root_bounds(page, root, root_margin);
    let (target_rect, intersection, is_intersecting, ratio) =
        intersection_geometry_from_bounds(page, node, root_bounds);
    (
        target_rect,
        intersection,
        root_bounds,
        is_intersecting,
        ratio,
    )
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
    yield_for_binding_delivery();
    flush_resize_observers(vm, host);
    flush_intersection_observers(vm, host);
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

struct IntersectionItem {
    node: NodeId,
    target_rect: PhysicalRect,
    intersection_rect: PhysicalRect,
    root_bounds: PhysicalRect,
    is_intersecting: bool,
    ratio: f64,
}

fn flush_intersection_observers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    struct Delivery {
        callback: Value,
        observer_obj: Value,
        entries: Vec<IntersectionItem>,
    }

    let deliveries = with_state_mut(|s| {
        let WaveWindState {
            page, observers, ..
        } = s;
        if !observers
            .intersection_observers
            .iter()
            .any(|entry| !entry.targets.is_empty())
        {
            return Vec::new();
        }
        page.ensure_layout();
        let mut deliveries = Vec::new();
        for entry in observers.intersection_observers.iter_mut() {
            if entry.targets.is_empty() {
                continue;
            }
            let root = entry.root;
            let root_bounds = compute_root_bounds(&mut *page, root, &entry.root_margin);
            let mut changed = Vec::new();
            for (node, last) in entry.targets.iter_mut() {
                let (target_rect, intersection_rect, is_intersecting, ratio) =
                    intersection_geometry_from_bounds(&mut *page, *node, root_bounds);
                if is_intersecting != *last {
                    *last = is_intersecting;
                    changed.push(IntersectionItem {
                        node: *node,
                        target_rect,
                        intersection_rect,
                        root_bounds,
                        is_intersecting,
                        ratio,
                    });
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
        let entry_proto = with_state(|s| s.protos.intersection_observer_entry);
        for item in delivery.entries {
            let obj = alloc_ordinary(vm, entry_proto);
            let target = with_state_mut(|s| s.wrap_node(vm, item.node));
            install_data(vm, host, obj, "target", target, true, true, true);
            let bounding = make_dom_rect(
                vm,
                host,
                item.target_rect.x as f64,
                item.target_rect.y as f64,
                item.target_rect.width as f64,
                item.target_rect.height as f64,
            );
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
            let intersection = make_dom_rect(
                vm,
                host,
                item.intersection_rect.x as f64,
                item.intersection_rect.y as f64,
                item.intersection_rect.width as f64,
                item.intersection_rect.height as f64,
            );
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
            let root_bounds = make_dom_rect(
                vm,
                host,
                item.root_bounds.x as f64,
                item.root_bounds.y as f64,
                item.root_bounds.width as f64,
                item.root_bounds.height as f64,
            );
            install_data(vm, host, obj, "rootBounds", root_bounds, true, true, true);
            install_data(
                vm,
                host,
                obj,
                "isIntersecting",
                if item.is_intersecting {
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
                Value::from_number(item.ratio),
                true,
                true,
                true,
            );
            install_data(
                vm,
                host,
                obj,
                "time",
                Value::from_number(0.0),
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
