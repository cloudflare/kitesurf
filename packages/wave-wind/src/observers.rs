// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `MutationObserver`, `ResizeObserver`, `IntersectionObserver`, `PerformanceObserver` and
//! `ReportingObserver`, plus the notification hooks called by `dom_bindings` and the event loop.

use wave_dom::NodeId;
use wave_layout::geometry::PhysicalRect;
use wind::error::{ErrorKind, JsError};
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::host::HostHooks;
use wind::HostHandle;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{
    HostObjData, IntersectionObserverEntry, MutationObserverEntry, MutationRecordData,
    MutationTarget, ResizeObserverEntry, WaveWindState, install_accessor, install_ctor,
    install_data, install_method, make_dom_rect, make_js_array, type_error, with_state,
    with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveGeometry, WaveNode, WavePage};

// ---------------------------------------------------------------------------
// Allocation helpers
// ---------------------------------------------------------------------------

fn alloc_host_obj(vm: &mut Vm, h: HostHandle, proto: Option<ObjectId>) -> ObjectId {
    let value = vm.alloc_host_object(h, false);
    let id = value.as_object().expect("host object is an object");
    let mut header = vm.heap.header(id);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.set_header(id, &header);
    id
}

fn alloc_ordinary(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.alloc_object(SlabClass::Class0, header)
}

fn alloc_plain(vm: &mut Vm) -> ObjectId {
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

fn mutation_id(vm: &Vm, this: Value) -> Result<u32, JsError> {
    let h = observer_handle(vm, this)?;
    with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::MutationObserver { id }) => Some(*id),
        _ => None,
    })
    .ok_or_else(|| type_error("Illegal invocation"))
}

fn resize_id(vm: &Vm, this: Value) -> Result<u32, JsError> {
    let h = observer_handle(vm, this)?;
    with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::ResizeObserver { id }) => Some(*id),
        _ => None,
    })
    .ok_or_else(|| type_error("Illegal invocation"))
}

fn intersection_id(vm: &Vm, this: Value) -> Result<u32, JsError> {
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

fn option_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    name: &str,
) -> Result<bool, JsError> {
    Ok(is_truthy(option_value(vm, host, options, name)?))
}

fn option_has(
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
// Installation
// ---------------------------------------------------------------------------

pub fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let object_proto = vm.intrinsics.object_proto;
    let mutation_proto = alloc_ordinary(vm, object_proto);
    let resize_proto = alloc_ordinary(vm, object_proto);
    let intersection_proto = alloc_ordinary(vm, object_proto);
    let intersection_entry_proto = alloc_ordinary(vm, object_proto);
    let performance_proto = alloc_ordinary(vm, object_proto);
    let reporting_proto = alloc_ordinary(vm, object_proto);

    with_state_mut(|s| {
        s.protos.mutation_observer = Some(mutation_proto);
        s.protos.resize_observer = Some(resize_proto);
        s.protos.intersection_observer = Some(intersection_proto);
        s.protos.intersection_observer_entry = Some(intersection_entry_proto);
    });

    // MutationObserver.prototype
    install_method(
        vm,
        host,
        mutation_proto,
        "observe",
        js_mutation_observer_observe,
    );
    install_method(
        vm,
        host,
        mutation_proto,
        "disconnect",
        js_mutation_observer_disconnect,
    );
    install_method(
        vm,
        host,
        mutation_proto,
        "takeRecords",
        js_mutation_observer_take_records,
    );
    install_ctor(
        vm,
        host,
        "MutationObserver",
        mutation_proto,
        js_mutation_observer_ctor,
    );

    // ResizeObserver.prototype
    install_method(
        vm,
        host,
        resize_proto,
        "observe",
        js_resize_observer_observe,
    );
    install_method(
        vm,
        host,
        resize_proto,
        "unobserve",
        js_resize_observer_unobserve,
    );
    install_method(
        vm,
        host,
        resize_proto,
        "disconnect",
        js_resize_observer_disconnect,
    );
    install_ctor(
        vm,
        host,
        "ResizeObserver",
        resize_proto,
        js_resize_observer_ctor,
    );

    // IntersectionObserver.prototype
    install_accessor(
        vm,
        host,
        intersection_proto,
        "root",
        Some(js_intersection_root_get),
        None,
    );
    install_accessor(
        vm,
        host,
        intersection_proto,
        "rootMargin",
        Some(js_intersection_root_margin_get),
        None,
    );
    install_accessor(
        vm,
        host,
        intersection_proto,
        "thresholds",
        Some(js_intersection_thresholds_get),
        None,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "observe",
        js_intersection_observer_observe,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "unobserve",
        js_intersection_observer_unobserve,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "disconnect",
        js_intersection_observer_disconnect,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "takeRecords",
        js_intersection_observer_take_records,
    );
    install_ctor(
        vm,
        host,
        "IntersectionObserver",
        intersection_proto,
        js_intersection_observer_ctor,
    );

    // IntersectionObserverEntry.prototype: `intersectionRatio` and `isIntersecting` are
    // feature-detected by Next.js's bundled intersection-observer polyfill.
    for name in [
        "boundingClientRect",
        "intersectionRect",
        "rootBounds",
        "intersectionRatio",
        "isIntersecting",
        "target",
        "time",
    ] {
        install_accessor(
            vm,
            host,
            intersection_entry_proto,
            name,
            Some(js_undefined_getter),
            None,
        );
    }
    install_ctor(
        vm,
        host,
        "IntersectionObserverEntry",
        intersection_entry_proto,
        js_illegal_constructor,
    );

    // PerformanceObserver.prototype + static supportedEntryTypes
    install_method(vm, host, performance_proto, "observe", js_noop_observe);
    install_method(
        vm,
        host,
        performance_proto,
        "disconnect",
        js_noop_disconnect,
    );
    install_method(
        vm,
        host,
        performance_proto,
        "takeRecords",
        js_empty_take_records,
    );
    let perf_ctor = install_ctor(
        vm,
        host,
        "PerformanceObserver",
        performance_proto,
        js_performance_observer_ctor,
    );
    let supported = make_js_array(vm, host, &[], None);
    install_data(
        vm,
        host,
        perf_ctor,
        "supportedEntryTypes",
        supported,
        false,
        true,
        true,
    );

    // ReportingObserver.prototype
    install_method(vm, host, reporting_proto, "observe", js_noop_observe);
    install_method(vm, host, reporting_proto, "disconnect", js_noop_disconnect);
    install_method(
        vm,
        host,
        reporting_proto,
        "takeRecords",
        js_empty_take_records,
    );
    install_ctor(
        vm,
        host,
        "ReportingObserver",
        reporting_proto,
        js_reporting_observer_ctor,
    );
}

// ---------------------------------------------------------------------------
// Constructors
// ---------------------------------------------------------------------------

fn js_illegal_constructor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

fn js_undefined_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn js_mutation_observer_ctor(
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

fn js_resize_observer_ctor(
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

fn js_intersection_observer_ctor(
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

fn js_performance_observer_ctor(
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

fn js_reporting_observer_ctor(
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

// ---------------------------------------------------------------------------
// MutationObserver methods
// ---------------------------------------------------------------------------

fn js_mutation_observer_observe(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = mutation_id(vm, this)?;
    let target_value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let target_node = WaveWindState::unwrap_node(vm, target_value)
        .ok_or_else(|| type_error("parameter 1 is not of type 'Node'"))?;
    let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let child_list = option_bool(vm, host, options, "childList")?;
    let attributes_present = option_has(vm, host, options, "attributes")?;
    let attribute_old_present = option_has(vm, host, options, "attributeOldValue")?;
    let filter_present = option_has(vm, host, options, "attributeFilter")?;
    let attributes = if attributes_present {
        option_bool(vm, host, options, "attributes")?
    } else {
        attribute_old_present || filter_present
    };
    let character_data_present = option_has(vm, host, options, "characterData")?;
    let character_old_present = option_has(vm, host, options, "characterDataOldValue")?;
    let character_data = if character_data_present {
        option_bool(vm, host, options, "characterData")?
    } else {
        character_old_present
    };
    let subtree = option_bool(vm, host, options, "subtree")?;
    let attribute_old_value = option_bool(vm, host, options, "attributeOldValue")?;
    let character_data_old_value = option_bool(vm, host, options, "characterDataOldValue")?;
    if attribute_old_value && !attributes {
        return Err(type_error(
            "The options object must set 'attributes' to true when setting 'attributeOldValue'.",
        ));
    }
    if character_data_old_value && !character_data {
        return Err(type_error(
            "The options object must set 'characterData' to true when setting 'characterDataOldValue'.",
        ));
    }
    if !child_list && !attributes && !character_data {
        return Err(type_error(
            "The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.",
        ));
    }
    with_state_mut(|s| {
        if let Some(entry) = s
            .observers
            .mutation_observers
            .iter_mut()
            .find(|entry| entry.id == id)
        {
            let target = MutationTarget {
                node: target_node,
                child_list,
                attributes,
                character_data,
                subtree,
                attribute_old_value,
                character_data_old_value,
            };
            if let Some(existing) = entry
                .targets
                .iter_mut()
                .find(|existing| existing.node == target_node)
            {
                *existing = target;
            } else {
                entry.targets.push(target);
            }
        }
    });
    Ok(Value::UNDEFINED)
}

fn js_mutation_observer_disconnect(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = mutation_id(vm, this)?;
    with_state_mut(|s| {
        if let Some(entry) = s
            .observers
            .mutation_observers
            .iter_mut()
            .find(|entry| entry.id == id)
        {
            entry.targets.clear();
            entry.queue.clear();
        }
    });
    Ok(Value::UNDEFINED)
}

fn js_mutation_observer_take_records(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = mutation_id(vm, this)?;
    let records = with_state_mut(|s| {
        s.observers
            .mutation_observers
            .iter_mut()
            .find(|entry| entry.id == id)
            .map(|entry| std::mem::take(&mut entry.queue))
            .unwrap_or_default()
    });
    let mut items = Vec::with_capacity(records.len());
    for record in &records {
        items.push(build_mutation_record(vm, host, record));
    }
    Ok(make_js_array(vm, host, &items, None))
}

// ---------------------------------------------------------------------------
// ResizeObserver methods
// ---------------------------------------------------------------------------

fn js_resize_observer_observe(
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

fn js_resize_observer_unobserve(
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

fn js_resize_observer_disconnect(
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

fn js_intersection_observer_observe(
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

fn js_intersection_observer_unobserve(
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

fn js_intersection_observer_disconnect(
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

fn js_intersection_observer_take_records(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = intersection_id(vm, this)?;
    Ok(make_js_array(vm, host, &[], None))
}

fn js_intersection_root_get(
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

fn js_intersection_root_margin_get(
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

fn js_intersection_thresholds_get(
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

fn js_noop_observe(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn js_noop_disconnect(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn js_empty_take_records(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(make_js_array(vm, host, &[], None))
}

// ---------------------------------------------------------------------------
// Notification hooks
// ---------------------------------------------------------------------------

fn should_notify(page: &WavePage, target: &MutationTarget, node: NodeId) -> bool {
    target.node == node || (target.subtree && page.contains(target.node, node))
}

pub fn notify_child_list(
    parent: NodeId,
    added: &[NodeId],
    removed: &[NodeId],
    prev: Option<NodeId>,
    next: Option<NodeId>,
) {
    with_state_mut(|s| {
        let WaveWindState {
            page, observers, ..
        } = s;
        if observers.mutation_observers.is_empty() {
            return;
        }
        let mut any = false;
        for entry in observers.mutation_observers.iter_mut() {
            if entry.targets.is_empty() {
                continue;
            }
            let matches = entry
                .targets
                .iter()
                .any(|target| target.child_list && should_notify(page, target, parent));
            if !matches {
                continue;
            }
            entry.queue.push(MutationRecordData {
                kind: "childList",
                target: parent,
                added_nodes: added.to_vec(),
                removed_nodes: removed.to_vec(),
                prev_sibling: prev,
                next_sibling: next,
                attribute_name: None,
                old_value: None,
            });
            any = true;
        }
        if any {
            observers.pending_mutation_delivery = true;
        }
    });
}

pub fn notify_attribute(target: NodeId, name: &str, old_value: Option<String>) {
    with_state_mut(|s| {
        let WaveWindState {
            page, observers, ..
        } = s;
        if observers.mutation_observers.is_empty() {
            return;
        }
        let mut any = false;
        for entry in observers.mutation_observers.iter_mut() {
            if entry.targets.is_empty() {
                continue;
            }
            let mut matches = false;
            let mut keep_old = false;
            for t in &entry.targets {
                if !t.attributes || !should_notify(page, t, target) {
                    continue;
                }
                matches = true;
                if t.attribute_old_value {
                    keep_old = true;
                    break;
                }
            }
            if !matches {
                continue;
            }
            entry.queue.push(MutationRecordData {
                kind: "attributes",
                target,
                added_nodes: Vec::new(),
                removed_nodes: Vec::new(),
                prev_sibling: None,
                next_sibling: None,
                attribute_name: Some(name.to_owned()),
                old_value: if keep_old { old_value.clone() } else { None },
            });
            any = true;
        }
        if any {
            observers.pending_mutation_delivery = true;
        }
    });
}

pub fn notify_character_data(target: NodeId, old_value: Option<String>) {
    with_state_mut(|s| {
        let WaveWindState {
            page, observers, ..
        } = s;
        if observers.mutation_observers.is_empty() {
            return;
        }
        let mut any = false;
        for entry in observers.mutation_observers.iter_mut() {
            if entry.targets.is_empty() {
                continue;
            }
            let mut matches = false;
            let mut keep_old = false;
            for t in &entry.targets {
                if !t.character_data || !should_notify(page, t, target) {
                    continue;
                }
                matches = true;
                if t.character_data_old_value {
                    keep_old = true;
                    break;
                }
            }
            if !matches {
                continue;
            }
            entry.queue.push(MutationRecordData {
                kind: "characterData",
                target,
                added_nodes: Vec::new(),
                removed_nodes: Vec::new(),
                prev_sibling: None,
                next_sibling: None,
                attribute_name: None,
                old_value: if keep_old { old_value.clone() } else { None },
            });
            any = true;
        }
        if any {
            observers.pending_mutation_delivery = true;
        }
    });
}

fn build_mutation_record(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    record: &MutationRecordData,
) -> Value {
    let obj = alloc_plain(vm);
    let kind = intern_js_str(vm, record.kind);
    install_data(vm, host, obj, "type", kind, true, true, true);
    let target = with_state_mut(|s| s.wrap_node(vm, record.target));
    install_data(vm, host, obj, "target", target, true, true, true);
    let added: Vec<Value> = record
        .added_nodes
        .iter()
        .map(|&node| with_state_mut(|s| s.wrap_node(vm, node)))
        .collect();
    let removed: Vec<Value> = record
        .removed_nodes
        .iter()
        .map(|&node| with_state_mut(|s| s.wrap_node(vm, node)))
        .collect();
    let added_arr = make_js_array(vm, host, &added, None);
    let removed_arr = make_js_array(vm, host, &removed, None);
    install_data(vm, host, obj, "addedNodes", added_arr, true, true, true);
    install_data(vm, host, obj, "removedNodes", removed_arr, true, true, true);
    let prev = match record.prev_sibling {
        Some(node) => with_state_mut(|s| s.wrap_node(vm, node)),
        None => Value::NULL,
    };
    let next = match record.next_sibling {
        Some(node) => with_state_mut(|s| s.wrap_node(vm, node)),
        None => Value::NULL,
    };
    install_data(vm, host, obj, "previousSibling", prev, true, true, true);
    install_data(vm, host, obj, "nextSibling", next, true, true, true);
    let attribute_name = match &record.attribute_name {
        Some(name) => intern_js_str(vm, name),
        None => Value::NULL,
    };
    install_data(
        vm,
        host,
        obj,
        "attributeName",
        attribute_name,
        true,
        true,
        true,
    );
    install_data(
        vm,
        host,
        obj,
        "attributeNamespace",
        Value::NULL,
        true,
        true,
        true,
    );
    let old_value = match &record.old_value {
        Some(value) => intern_js_str(vm, value),
        None => Value::NULL,
    };
    install_data(vm, host, obj, "oldValue", old_value, true, true, true);
    Value::from_object(obj)
}

pub fn flush_mutation_observers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    struct Delivery {
        callback: Value,
        observer_obj: Value,
        records: Vec<MutationRecordData>,
    }

    let deliveries = with_state_mut(|s| {
        if s.observers.mutation_observers.is_empty() {
            s.observers.pending_mutation_delivery = false;
            return Vec::new();
        }
        let pending = s.observers.pending_mutation_delivery;
        let any_queued = s
            .observers
            .mutation_observers
            .iter()
            .any(|entry| !entry.queue.is_empty());
        if !pending && !any_queued {
            return Vec::new();
        }
        let mut deliveries = Vec::new();
        for entry in s.observers.mutation_observers.iter_mut() {
            if entry.queue.is_empty() {
                continue;
            }
            deliveries.push(Delivery {
                callback: entry.callback,
                observer_obj: entry.observer_obj,
                records: std::mem::take(&mut entry.queue),
            });
        }
        s.observers.pending_mutation_delivery = false;
        deliveries
    });

    for delivery in deliveries {
        let mut items = Vec::with_capacity(delivery.records.len());
        for record in &delivery.records {
            items.push(build_mutation_record(vm, host, record));
        }
        let records = make_js_array(vm, host, &items, None);
        let _ = vm.call_value(
            delivery.callback,
            delivery.observer_obj,
            &[records, delivery.observer_obj],
            host,
        );
    }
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
        Some(root_node) => page.bounding_client_rect(root_node),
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
    page.ensure_layout();
    let Some(target_rect) = page.layout.bounding_client_rect(node) else {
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

pub fn flush_layout_observers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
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
                let rect = (&mut *page).bounding_client_rect(*node);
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
