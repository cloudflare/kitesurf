// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared observer allocation helpers, host-object handle lookups, option readers and constructors.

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
use crate::strings::with_js_str;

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

fn push_threshold(thresholds: &mut Vec<f64>, raw: f64) -> Result<(), JsError> {
    if !raw.is_finite() || !(0.0..=1.0).contains(&raw) {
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
    if let Some(number) = value.as_f64() {
        push_threshold(&mut thresholds, number)?;
    } else if value.is_object() {
        let length_atom = vm.intern("length");
        let length_value = wind::vm::get_property(vm, host, value, length_atom)?;
        let length = length_value
            .as_f64()
            .map(|n| n.max(0.0) as usize)
            .unwrap_or(0);
        for index in 0..length {
            let item = wind::vm::get_element(vm, host, value, Value::from_i32(index as i32))?;
            if let Some(number) = item.as_f64() {
                push_threshold(&mut thresholds, number)?;
            }
        }
    }
    if thresholds.is_empty() {
        thresholds.push(0.0);
    }
    thresholds.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    thresholds.dedup();
    Ok(thresholds)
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
    let mut root_margin = "0px".to_owned();
    let mut thresholds = vec![0.0];
    if !options.is_nullish() {
        let root_value = option_value(vm, host, options, "root")?;
        if !root_value.is_nullish() {
            let node = WaveWindState::unwrap_node(vm, root_value)
                .ok_or_else(|| type_error("root must be an Element or Document"))?;
            root = Some(node);
        }
        let margin_value = option_value(vm, host, options, "rootMargin")?;
        if !margin_value.is_undefined() && !margin_value.is_null() {
            root_margin = with_js_str(vm, margin_value, |s| s.to_owned());
        }
        let threshold_value = option_value(vm, host, options, "threshold")?;
        if !threshold_value.is_undefined() && !threshold_value.is_null() {
            thresholds = parse_thresholds(vm, host, threshold_value)?;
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
                root_margin,
                thresholds,
                targets: Vec::new(),
            });
    });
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

pub(super) fn js_performance_observer_ctor(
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
