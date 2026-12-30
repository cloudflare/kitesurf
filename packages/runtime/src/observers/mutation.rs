// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! MutationObserver methods, mutation notification hooks and queued-record delivery.

use std::cell::RefCell;
use std::collections::HashMap;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use super::common::{alloc_ordinary, mutation_id, option_bool, option_has};
use crate::state::{
    MutationRecordData, MutationTarget, WaveWindState, install_data, make_js_array, type_error,
    with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveNode, WavePage};

thread_local! {
    static ATTRIBUTE_FILTERS: RefCell<HashMap<(u32, u32), Vec<String>>> =
        RefCell::new(HashMap::new());
}

fn attribute_filter_allows(id: u32, target: NodeId, name: &str) -> bool {
    ATTRIBUTE_FILTERS.with(|filters| {
        let filters = filters.borrow();
        match filters.get(&(id, target.raw())) {
            Some(names) => names.iter().any(|n| n.eq_ignore_ascii_case(name)),
            None => true,
        }
    })
}

fn read_attribute_filter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
) -> Result<Vec<String>, JsError> {
    let atom = vm.intern("attributeFilter");
    let value = wind::vm::get_property(vm, host, options, atom)?;
    if value.is_nullish() {
        return Ok(Vec::new());
    }
    let len_atom = vm.intern("length");
    let len_value = wind::vm::get_property(vm, host, value, len_atom)?;
    let len = len_value.as_f64().unwrap_or(0.0).max(0.0) as i32;
    let mut out = Vec::with_capacity(len.max(0) as usize);
    for index in 0..len {
        let item = wind::vm::get_element(vm, host, value, Value::from_i32(index))?;
        out.push(with_js_str(vm, item, |s| s.to_owned()));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// MutationObserver methods
// ---------------------------------------------------------------------------

pub(super) fn js_mutation_observer_observe(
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
    let attribute_filter = if filter_present {
        Some(read_attribute_filter(vm, host, options)?)
    } else {
        None
    };
    if attributes_present && !attributes && (attribute_old_present || filter_present) {
        return Err(type_error(
            "The options object must set 'attributes' to true when setting 'attributeOldValue' or 'attributeFilter'.",
        ));
    }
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
    let key = (id, target_node.raw());
    ATTRIBUTE_FILTERS.with(|filters| match attribute_filter {
        Some(names) => {
            filters.borrow_mut().insert(key, names);
        }
        None => {
            filters.borrow_mut().remove(&key);
        }
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn js_mutation_observer_disconnect(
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
    ATTRIBUTE_FILTERS.with(|filters| filters.borrow_mut().retain(|(oid, _), _| *oid != id));
    Ok(Value::UNDEFINED)
}

const MUTATION_NS_SEP: char = '\u{1f}';

fn split_record_attribute_name(raw: &str) -> (&str, Option<&str>) {
    match raw.split_once(MUTATION_NS_SEP) {
        Some((name, ns)) => (name, Some(ns)),
        None => (raw, None),
    }
}

pub(super) fn js_mutation_observer_take_records(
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
    let (plain_name, _) = split_record_attribute_name(name);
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
            let entry_id = entry.id;
            let mut matches = false;
            let mut keep_old = false;
            for t in &entry.targets {
                if !t.attributes || !should_notify(page, t, target) {
                    continue;
                }
                if !attribute_filter_allows(entry_id, t.node, plain_name) {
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

fn mutation_record_proto(vm: &mut Vm) -> Option<ObjectId> {
    let atom = vm.intern("__ks_mutation_record_proto");
    vm.global_binding(atom)
        .and_then(|binding| binding.value.as_object())
}

fn build_mutation_record(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    record: &MutationRecordData,
) -> Value {
    let proto = mutation_record_proto(vm);
    let obj = alloc_ordinary(vm, proto);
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
    let (attribute_name, attribute_namespace) = match &record.attribute_name {
        Some(raw) => {
            let (plain, ns) = split_record_attribute_name(raw);
            let name_val = intern_js_str(vm, plain);
            let ns_val = match ns {
                Some(uri) => intern_js_str(vm, uri),
                None => Value::NULL,
            };
            (name_val, ns_val)
        }
        None => (Value::NULL, Value::NULL),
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
        attribute_namespace,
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
    let base = vm.enter_host_roots();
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
    vm.exit_host_roots(base);
}
