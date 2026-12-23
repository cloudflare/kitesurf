// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 Set algebra methods and their set-like record helpers.

use super::keyed::{next_entry, remove, set_add_value, size};
use super::weak;
use super::weak::{Host, bool_value, global_proto, is_callable_value, this_payload};
use super::{alloc_set_instance, has_entry};
use crate::builtins::{FALSE, R, TRUE, arg, err, to_bool, to_num, with_roots};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SetData};
use crate::value::Value;
use crate::vm::{Vm, get_property};

struct SetRecord {
    object: Value,
    size: f64,
    has: Value,
    keys: Value,
}

#[rustfmt::skip]
fn set_record(vm: &mut Vm, host: Host<'_>, value: Value) -> R<SetRecord> {
    if value.as_object().is_none() { return Err(err(ErrorKind::TypeError, "Set operation argument is not an object")); }
    let size_atom = vm.atoms.intern("size");
    let raw_size = get_property(vm, host, value, size_atom)?;
    let num_size = to_num(vm, host, raw_size)?;
    if num_size.is_nan() { return Err(err(ErrorKind::TypeError, "Set-like object size is NaN")); }
    let int_size = num_size.trunc();
    if int_size < 0.0 { return Err(err(ErrorKind::RangeError, "Set-like object size is negative")); }
    let has_atom = vm.atoms.intern("has");
    let has = get_property(vm, host, value, has_atom)?;
    if !is_callable_value(vm, has) { return Err(err(ErrorKind::TypeError, "Set-like has is not callable")); }
    let keys_atom = vm.atoms.intern("keys");
    let keys = get_property(vm, host, value, keys_atom)?;
    if !is_callable_value(vm, keys) { return Err(err(ErrorKind::TypeError, "Set-like keys is not callable")); }
    Ok(SetRecord { object: value, size: int_size, has, keys })
}

#[rustfmt::skip]
fn record_has(vm: &mut Vm, host: Host<'_>, record: &SetRecord, value: Value) -> R<bool> {
    let result = vm.call_value(record.has, record.object, &[value], host)?;
    Ok(to_bool(vm, result))
}

/// The result is a rooted object from the start, so the collector traces the values it holds
/// while the other collection's methods run.
fn result_set(vm: &mut Vm, host: Host<'_>, data: SetData) -> R<(Value, u32)> {
    let proto = global_proto(vm, host, "Set")?;
    let result = alloc_set_instance(vm, proto, data);
    vm.root_temp(result);
    let payload = set_this_payload(vm, result, "Set.prototype.values")?;
    Ok((result, payload))
}

fn copy_set(vm: &mut Vm, host: Host<'_>, payload: u32) -> R<(Value, u32)> {
    let data = vm.heap.sets.get_raw(payload).cloned();
    result_set(vm, host, data.unwrap_or_default())
}

#[rustfmt::skip]
fn set_this_payload(vm: &Vm, this: Value, method: &'static str) -> R<u32> {
    this_payload(vm, this, ObjectKind::Set, method)
}

#[rustfmt::skip]
fn for_each_live_set(vm: &mut Vm, payload: u32, mut f: impl FnMut(&mut Vm, Value) -> R<bool>) -> R<bool> {
    let mut cursor = 0;
    while let Some(value) = next_entry(vm, payload, &mut cursor) {
        if !f(vm, value)? { return Ok(false); }
    }
    Ok(true)
}

#[rustfmt::skip]
fn start_record_keys(vm: &mut Vm, host: Host<'_>, record: &SetRecord) -> R<(Value, Value)> {
    let iterator = vm.call_value(record.keys, record.object, &[], host)?;
    if iterator.as_object().is_none() {
        return Err(err(ErrorKind::TypeError, "Set-like keys did not return an object"));
    }
    let next = weak::iterator_next(vm, host, iterator)?;
    Ok((iterator, next))
}

#[rustfmt::skip]
fn scan_keys_iterator(vm: &mut Vm, host: Host<'_>, iterator: Value, next: Value, mut f: impl FnMut(&mut Vm, Host<'_>, Value) -> R<bool>) -> R<()> {
    with_roots(vm, |vm| {
        vm.root_temp(iterator);
        vm.root_temp(next);
        loop {
            let Some(value) = weak::iterator_step_value(vm, host, iterator, next)? else { return Ok(()); };
            let base = vm.enter_roots();
            vm.root_temp(value);
            let stop = f(vm, host, value);
            vm.exit_roots(base);
            if !stop? { weak::close_iterator(vm, host, iterator)?; return Ok(()); }
        }
    })
}

#[rustfmt::skip]
fn scan_record_keys(vm: &mut Vm, host: Host<'_>, record: &SetRecord, f: impl FnMut(&mut Vm, Host<'_>, Value) -> R<bool>) -> R<()> {
    with_roots(vm, |vm| {
        let (iterator, next) = start_record_keys(vm, host, record)?;
        scan_keys_iterator(vm, host, iterator, next, f)
    })
}

#[rustfmt::skip]
pub(super) fn set_union(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this, "Set.prototype.union")?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let (iterator, next) = start_record_keys(vm, host, &record)?;
        vm.root_temp(iterator);
        vm.root_temp(next);
        let (result, out) = copy_set(vm, host, payload)?;
        scan_keys_iterator(vm, host, iterator, next, |vm, _, value| {
            set_add_value(vm, out, value);
            Ok(true)
        })?;
        Ok(result)
    })
}

#[rustfmt::skip]
pub(super) fn set_intersection(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this, "Set.prototype.intersection")?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let (result, out) = result_set(vm, host, SetData::default())?;
        if (size::<Value>(vm, payload) as f64) <= record.size {
            for_each_live_set(vm, payload, |vm, value| {
                if record_has(vm, host, &record, value)? { set_add_value(vm, out, value); }
                Ok(true)
            })?;
        } else {
            let (iterator, next) = start_record_keys(vm, host, &record)?;
            vm.root_temp(iterator);
            vm.root_temp(next);
            scan_keys_iterator(vm, host, iterator, next, |vm, _, value| {
                if has_entry::<Value>(vm, payload, value) { set_add_value(vm, out, value); }
                Ok(true)
            })?;
        }
        Ok(result)
    })
}

#[rustfmt::skip]
pub(super) fn set_difference(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this, "Set.prototype.difference")?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let (result, out) = copy_set(vm, host, payload)?;
        if (size::<Value>(vm, payload) as f64) <= record.size {
            for_each_live_set(vm, out, |vm, value| {
                if record_has(vm, host, &record, value)? { remove::<Value>(vm, out, value); }
                Ok(true)
            })?;
        } else {
            scan_record_keys(vm, host, &record, |vm, _, value| {
                remove::<Value>(vm, out, value);
                Ok(true)
            })?;
        }
        Ok(result)
    })
}

#[rustfmt::skip]
pub(super) fn set_symmetric_difference(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this, "Set.prototype.symmetricDifference")?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let (iterator, next) = start_record_keys(vm, host, &record)?;
        vm.root_temp(iterator);
        vm.root_temp(next);
        let (result, out) = copy_set(vm, host, payload)?;
        scan_keys_iterator(vm, host, iterator, next, |vm, _, value| {
            if has_entry::<Value>(vm, payload, value) { remove::<Value>(vm, out, value); } else { set_add_value(vm, out, value); }
            Ok(true)
        })?;
        Ok(result)
    })
}

#[rustfmt::skip]
pub(super) fn set_is_subset_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this, "Set.prototype.isSubsetOf")?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if (size::<Value>(vm, payload) as f64) > record.size { return Ok(FALSE); }
        let subset = for_each_live_set(vm, payload, |vm, value| record_has(vm, host, &record, value))?;
        Ok(bool_value(subset))
    })
}

#[rustfmt::skip]
pub(super) fn set_is_superset_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this, "Set.prototype.isSupersetOf")?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if (size::<Value>(vm, payload) as f64) < record.size { return Ok(FALSE); }
        let mut result = TRUE;
        scan_record_keys(vm, host, &record, |vm, _, value| {
            if !has_entry::<Value>(vm, payload, value) { result = FALSE; return Ok(false); }
            Ok(true)
        })?;
        Ok(result)
    })
}

#[rustfmt::skip]
pub(super) fn set_is_disjoint_from(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this, "Set.prototype.isDisjointFrom")?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if (size::<Value>(vm, payload) as f64) <= record.size {
            let disjoint = for_each_live_set(vm, payload, |vm, value| Ok(!record_has(vm, host, &record, value)?))?;
            return Ok(bool_value(disjoint));
        }
        let mut disjoint = TRUE;
        scan_record_keys(vm, host, &record, |vm, _, value| {
            if has_entry::<Value>(vm, payload, value) { disjoint = FALSE; return Ok(false); }
            Ok(true)
        })?;
        Ok(disjoint)
    })
}
