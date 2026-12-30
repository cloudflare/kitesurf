// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared observer allocation helpers, host-object handle lookups, option readers and constructors.

use std::cell::RefCell;

use rustc_hash::FxHashMap;
use wave_dom::NodeId;
use wave_layout::geometry::PhysicalRect;
use wind::HostHandle;
use wind::error::{ErrorKind, JsError};
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{
    HostObjData, IntersectionObserverEntry, MutationObserverEntry, ResizeObserverEntry,
    WaveWindState, type_error, with_state, with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::WaveNode;

// ---------------------------------------------------------------------------
// Allocation helpers
// ---------------------------------------------------------------------------

pub(super) fn alloc_host_obj(vm: &mut Vm, h: HostHandle, proto: Option<ObjectId>) -> ObjectId {
    let value = vm.alloc_host_object(h, false);
    let id = value.as_object().expect("host object is an object");
    let mut header = vm.heap.header(id);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.set_header(id, &header);
    id
}

pub(super) fn alloc_ordinary(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.alloc_object(SlabClass::Class0, header)
}

pub(super) fn alloc_plain(vm: &mut Vm) -> ObjectId {
    let proto = vm.intrinsics.object_proto;
    alloc_ordinary(vm, proto)
}

fn host_handle_of(vm: &Vm, value: Value) -> Option<HostHandle> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    (header.kind == ObjectKind::Host).then(|| header.host_handle())
}

fn is_truthy(value: Value) -> bool {
    if value.is_nullish() {
        return false;
    }
    if let Some(b) = value.as_bool() {
        return b;
    }
    if let Some(n) = value.as_f64() {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(sid) = value.as_string() {
        return sid != wind::value::StringId::EMPTY;
    }
    true
}

fn observer_handle(vm: &Vm, this: Value) -> Result<HostHandle, JsError> {
    host_handle_of(vm, this).ok_or_else(|| type_error("Illegal invocation"))
}

pub(super) fn mutation_id(vm: &Vm, this: Value) -> Result<u32, JsError> {
    let h = observer_handle(vm, this)?;
    with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::MutationObserver { id }) => Some(*id),
        _ => None,
    })
    .ok_or_else(|| type_error("Illegal invocation"))
}

pub(super) fn resize_id(vm: &Vm, this: Value) -> Result<u32, JsError> {
    let h = observer_handle(vm, this)?;
    with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::ResizeObserver { id }) => Some(*id),
        _ => None,
    })
    .ok_or_else(|| type_error("Illegal invocation"))
}

pub(super) fn intersection_id(vm: &Vm, this: Value) -> Result<u32, JsError> {
    let h = observer_handle(vm, this)?;
    with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::IntersectionObserver { id }) => Some(*id),
        _ => None,
    })
    .ok_or_else(|| type_error("Illegal invocation"))
}

fn option_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    name: &str,
) -> Result<Value, JsError> {
    if options.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    let atom = vm.intern(name);
    wind::vm::get_property(vm, host, options, atom)
}

pub(super) fn option_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    name: &str,
) -> Result<bool, JsError> {
    Ok(is_truthy(option_value(vm, host, options, name)?))
}

pub(super) fn option_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    name: &str,
) -> Result<bool, JsError> {
    if options.is_nullish() {
        return Ok(false);
    }
    let atom = vm.intern(name);
    wind::vm::has_property(vm, host, options, atom)
}

// ---------------------------------------------------------------------------
// IntersectionObserver options and per-observer state
// ---------------------------------------------------------------------------

/// A rootMargin or scrollMargin component, in CSS pixels or percent of the box.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Margin {
    pub(super) value: f64,
    pub(super) percent: bool,
}

/// One measured IntersectionObserverEntry, ready to become a JS record.
#[derive(Clone, Copy, Debug)]
pub(super) struct ObserverMeasurement {
    pub(super) node: NodeId,
    pub(super) time: f64,
    pub(super) root_bounds: Option<PhysicalRect>,
    pub(super) bounding: PhysicalRect,
    pub(super) intersection: PhysicalRect,
    pub(super) is_intersecting: bool,
    pub(super) ratio: f64,
    pub(super) is_visible: bool,
}

/// State tracked for one observed target.
#[derive(Default)]
pub(super) struct TargetState {
    pub(super) measurement: Option<ObserverMeasurement>,
    pub(super) foreign_document: bool,
}

/// State that the existing `IntersectionObserverEntry` struct does not carry.
#[derive(Default)]
pub(super) struct IntersectionExtra {
    pub(super) root_margin: Vec<Margin>,
    pub(super) scroll_margin: Vec<Margin>,
    pub(super) scroll_margin_text: String,
    pub(super) delay: f64,
    pub(super) track_visibility: bool,
    pub(super) targets: FxHashMap<u32, TargetState>,
    pub(super) pending: Vec<ObserverMeasurement>,
}

thread_local! {
    static INTERSECTION_EXTRAS: RefCell<FxHashMap<u32, IntersectionExtra>> =
        RefCell::new(FxHashMap::default());
}

pub(super) fn install_intersection_extra(id: u32, extra: IntersectionExtra) {
    INTERSECTION_EXTRAS.with(|extras| {
        extras.borrow_mut().insert(id, extra);
    });
}

pub(super) fn with_intersection_extra<R>(
    id: u32,
    f: impl FnOnce(&mut IntersectionExtra) -> R,
) -> R {
    INTERSECTION_EXTRAS.with(|extras| {
        let mut extras = extras.borrow_mut();
        f(extras.entry(id).or_default())
    })
}

fn dom_syntax_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, message: &str) -> JsError {
    let ctor_atom = vm.intern("DOMException");
    let ctor = vm
        .global_binding(ctor_atom)
        .map(|binding| binding.value)
        .unwrap_or(Value::UNDEFINED);
    if wind::vm::is_callable(vm, ctor) {
        let text = intern_js_str(vm, message);
        let name = intern_js_str(vm, "SyntaxError");
        if let Ok(value) = vm.call_value(ctor, Value::UNDEFINED, &[text, name], host) {
            let error = JsError::new(ErrorKind::Error, format!("SyntaxError: {message}"));
            vm.record_thrown_value(error.clone(), value);
            return error;
        }
    }
    JsError::new(ErrorKind::SyntaxError, message)
}

fn parse_margin_part(part: &str, allow_percent: bool) -> Option<Margin> {
    let bytes = part.as_bytes();
    let mut index = 0usize;
    if matches!(bytes.first().copied(), Some(b'+' | b'-')) {
        index += 1;
    }
    let mut seen_dot = false;
    let mut seen_digit = false;
    while let Some(&byte) = bytes.get(index) {
        if byte.is_ascii_digit() {
            seen_digit = true;
            index += 1;
        } else if byte == b'.' && !seen_dot {
            seen_dot = true;
            index += 1;
        } else {
            break;
        }
    }
    if !seen_digit {
        return None;
    }
    let number = part[..index].parse::<f64>().ok()?;
    if !number.is_finite() {
        return None;
    }
    let unit = part[index..].to_ascii_lowercase();
    if unit == "%" {
        return allow_percent.then_some(Margin {
            value: number,
            percent: true,
        });
    }
    let pixels: f64 = match unit.as_str() {
        "px" => 1.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "q" => 96.0 / 101.6,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        _ => return None,
    };
    Some(Margin {
        value: (number * pixels).floor(),
        percent: false,
    })
}

fn parse_margins(text: &str, allow_percent: bool) -> Option<Vec<Margin>> {
    let trimmed = text.trim();
    let parts: Vec<&str> = if trimmed.is_empty() {
        vec!["0px"]
    } else {
        trimmed.split_whitespace().collect()
    };
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut values = Vec::with_capacity(4);
    for part in parts {
        values.push(parse_margin_part(part, allow_percent)?);
    }
    Some(match values.len() {
        1 => vec![values[0], values[0], values[0], values[0]],
        2 => vec![values[0], values[1], values[0], values[1]],
        3 => vec![values[0], values[1], values[2], values[1]],
        _ => values,
    })
}

pub(super) fn serialize_margins(margins: &[Margin]) -> String {
    margins
        .iter()
        .map(|margin| {
            if margin.percent {
                format!("{}%", margin.value)
            } else {
                format!("{}px", margin.value)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn read_margins(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<(Vec<Margin>, String), JsError> {
    let text = if value.is_undefined() || value.is_null() {
        String::new()
    } else {
        with_js_str(vm, value, |s| s.to_owned())
    };
    let Some(margins) = parse_margins(&text, true) else {
        return Err(dom_syntax_error(vm, host, "invalid root margin"));
    };
    let serialized = serialize_margins(&margins);
    Ok((margins, serialized))
}

fn js_number(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> f64 {
    if let Some(number) = value.as_f64() {
        return number;
    }
    let atom = vm.intern("Number");
    let ctor = vm
        .global_binding(atom)
        .map(|binding| binding.value)
        .unwrap_or(Value::UNDEFINED);
    if wind::vm::is_callable(vm, ctor)
        && let Ok(converted) = vm.call_value(ctor, Value::UNDEFINED, &[value], host)
        && let Some(number) = converted.as_f64()
    {
        return number;
    }
    f64::NAN
}

fn push_threshold(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    thresholds: &mut Vec<f64>,
    value: Value,
) -> Result<(), JsError> {
    let raw = js_number(vm, host, value);
    if raw.is_nan() {
        return Err(type_error("threshold is not a number"));
    }
    if !(0.0..=1.0).contains(&raw) {
        return Err(JsError::new(
            ErrorKind::RangeError,
            "Threshold values must be in the range [0, 1].",
        ));
    }
    thresholds.push(raw);
    Ok(())
}

fn parse_thresholds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<f64>, JsError> {
    let mut thresholds = Vec::new();
    if value.is_object() {
        let length_atom = vm.intern("length");
        let length_value = wind::vm::get_property(vm, host, value, length_atom)?;
        let length = length_value
            .as_f64()
            .map(|n| n.max(0.0) as usize)
            .unwrap_or(0);
        for index in 0..length {
            let item = wind::vm::get_element(vm, host, value, Value::from_i32(index as i32))?;
            push_threshold(vm, host, &mut thresholds, item)?;
        }
    } else {
        push_threshold(vm, host, &mut thresholds, value)?;
    }
    if thresholds.is_empty() {
        thresholds.push(0.0);
    }
    thresholds.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    thresholds.dedup();
    Ok(thresholds)
}

// ---------------------------------------------------------------------------
// Constructors
// ---------------------------------------------------------------------------

pub(super) fn js_illegal_constructor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

pub(super) fn js_undefined_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn js_mutation_observer_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !wind::vm::is_callable(vm, callback) {
        return Err(type_error("parameter 1 is not of type 'Function'"));
    }
    let id = with_state_mut(|s| {
        let id = s.observers.next_id;
        s.observers.next_id = s.observers.next_id.wrapping_add(1);
        id
    });
    let proto = with_state(|s| s.protos.mutation_observer);
    let h = with_state_mut(|s| s.host_objs.alloc(HostObjData::MutationObserver { id }));
    let obj = alloc_host_obj(vm, h, proto);
    with_state_mut(|s| {
        s.observers.mutation_observers.push(MutationObserverEntry {
            id,
            callback,
            observer_obj: Value::from_object(obj),
            targets: Vec::new(),
            queue: Vec::new(),
        });
    });
    Ok(Value::from_object(obj))
}

pub(super) fn js_resize_observer_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !wind::vm::is_callable(vm, callback) {
        return Err(type_error("parameter 1 is not of type 'Function'"));
    }
    let id = with_state_mut(|s| {
        let id = s.observers.next_id;
        s.observers.next_id = s.observers.next_id.wrapping_add(1);
        id
    });
    let proto = with_state(|s| s.protos.resize_observer);
    let h = with_state_mut(|s| s.host_objs.alloc(HostObjData::ResizeObserver { id }));
    let obj = alloc_host_obj(vm, h, proto);
    with_state_mut(|s| {
        s.observers.resize_observers.push(ResizeObserverEntry {
            id,
            callback,
            observer_obj: Value::from_object(obj),
            targets: Vec::new(),
        });
    });
    Ok(Value::from_object(obj))
}

pub(super) fn js_intersection_observer_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !wind::vm::is_callable(vm, callback) {
        return Err(type_error("parameter 1 is not of type 'Function'"));
    }
    let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let mut root = None;
    let mut root_margin = vec![Margin::default(); 4];
    let mut root_margin_text = "0px 0px 0px 0px".to_owned();
    let mut scroll_margin = vec![Margin::default(); 4];
    let mut scroll_margin_text = "0px 0px 0px 0px".to_owned();
    let mut thresholds = vec![0.0];
    let mut delay = 0.0f64;
    let mut track_visibility = false;
    if !options.is_nullish() {
        let root_value = option_value(vm, host, options, "root")?;
        if !root_value.is_nullish() {
            let node = WaveWindState::unwrap_node(vm, root_value)
                .ok_or_else(|| type_error("root must be an Element or Document"))?;
            let kind = with_state(|s| s.page.node_type(node));
            if kind != 1 && kind != 9 {
                return Err(type_error("root must be an Element or Document"));
            }
            root = Some(node);
        }
        let margin_value = option_value(vm, host, options, "rootMargin")?;
        (root_margin, root_margin_text) = read_margins(vm, host, margin_value)?;
        let scroll_value = option_value(vm, host, options, "scrollMargin")?;
        (scroll_margin, scroll_margin_text) = read_margins(vm, host, scroll_value)?;
        let threshold_value = option_value(vm, host, options, "threshold")?;
        if !threshold_value.is_undefined() && !threshold_value.is_null() {
            thresholds = parse_thresholds(vm, host, threshold_value)?;
        }
        let delay_value = option_value(vm, host, options, "delay")?;
        if !delay_value.is_undefined() && !delay_value.is_null() {
            delay = js_number(vm, host, delay_value).trunc();
            if !delay.is_finite() {
                delay = 0.0;
            }
        }
        track_visibility = option_bool(vm, host, options, "trackVisibility")?;
        if track_visibility && delay < 100.0 {
            delay = 100.0;
        }
    }
    let id = with_state_mut(|s| {
        let id = s.observers.next_id;
        s.observers.next_id = s.observers.next_id.wrapping_add(1);
        id
    });
    let proto = with_state(|s| s.protos.intersection_observer);
    let h = with_state_mut(|s| s.host_objs.alloc(HostObjData::IntersectionObserver { id }));
    let obj = alloc_host_obj(vm, h, proto);
    with_state_mut(|s| {
        s.observers
            .intersection_observers
            .push(IntersectionObserverEntry {
                id,
                callback,
                observer_obj: Value::from_object(obj),
                root,
                root_margin: root_margin_text,
                thresholds,
                targets: Vec::new(),
            });
    });
    install_intersection_extra(
        id,
        IntersectionExtra {
            root_margin,
            scroll_margin,
            scroll_margin_text,
            delay,
            track_visibility,
            targets: FxHashMap::default(),
            pending: Vec::new(),
        },
    );
    Ok(Value::from_object(obj))
}

fn constructor_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<ObjectId, JsError> {
    let atom = vm.intern("prototype");
    let proto_value = wind::vm::get_property(vm, host, this, atom)?;
    Ok(proto_value
        .as_object()
        .unwrap_or_else(|| vm.intrinsics.object_proto.expect("Object.prototype")))
}

pub(super) fn js_reporting_observer_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !wind::vm::is_callable(vm, callback) {
        return Err(type_error("parameter 1 is not of type 'Function'"));
    }
    let proto = constructor_proto(vm, host, this)?;
    Ok(Value::from_object(alloc_ordinary(vm, Some(proto))))
}
