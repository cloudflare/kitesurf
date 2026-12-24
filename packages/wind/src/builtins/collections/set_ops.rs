// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 Set algebra methods and their set-like record helpers.

use super::keyed::{next_entry, remove, set_add_obj, size};
use super::weak;
use super::weak::{Host, bool_value, is_callable_value, this_object_payload};
use super::{alloc_set_instance, has_entry};
use crate::builtins::{FALSE, R, TRUE, arg, err, to_bool, to_num, with_roots};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SetData};
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, get_property};

struct SetRecord {
    object: Value,
    size: f64,
    has: Value,
    keys: Value,
}

#[rustfmt::skip]
#[optimize(size)]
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
    vm.root_temp(has);
    let keys_atom = vm.atoms.intern("keys");
    let keys = get_property(vm, host, value, keys_atom)?;
    if !is_callable_value(vm, keys) { return Err(err(ErrorKind::TypeError, "Set-like keys is not callable")); }
    vm.root_temp(keys);
    Ok(SetRecord { object: value, size: int_size, has, keys })
}

#[rustfmt::skip]
#[optimize(size)]
fn record_has(vm: &mut Vm, host: Host<'_>, record: &SetRecord, value: Value) -> R<bool> {
    let result = vm.call_value(record.has, record.object, &[value], host)?;
    Ok(to_bool(vm, result))
}

/// The result is a rooted object from the start, so the collector traces the values it holds
/// while the other collection's methods run.
#[optimize(size)]
fn result_set(vm: &mut Vm, _host: Host<'_>, data: SetData) -> R<(Value, ObjectId)> {
    let proto = vm
        .intrinsics
        .set_proto
        .ok_or_else(|| err(ErrorKind::InternalError, "Set prototype missing"))?;
    let result = alloc_set_instance(vm, proto, data);
    vm.root_temp(result);
    let id = set_this_id(vm, result, "Set.prototype.values")?;
    Ok((result, id))
}

#[optimize(size)]
fn copy_set(vm: &mut Vm, host: Host<'_>, this_id: ObjectId) -> R<(Value, ObjectId)> {
    let payload = vm.heap.header(this_id).payload as u32;
    let data = vm.heap.sets.get_raw(payload).cloned();
    result_set(vm, host, data.unwrap_or_default())
}

#[rustfmt::skip]
#[optimize(size)]
fn set_this_id(vm: &Vm, this: Value, method: &'static str) -> R<ObjectId> {
    this_object_payload(vm, this, ObjectKind::Set, method).map(|(id, _)| id)
}

#[rustfmt::skip]
#[optimize(size)]
fn for_each_live_set(vm: &mut Vm, set_id: ObjectId, mut f: impl FnMut(&mut Vm, Value) -> R<bool>) -> R<bool> {
    let mut cursor = 0;
    loop {
        let payload = vm.heap.header(set_id).payload as u32;
        let Some(value) = next_entry(vm, payload, &mut cursor) else { break; };
        let roots = vm.heap.roots.len();
        vm.root_temp(value);
        let keep = f(vm, value);
        vm.heap.roots.truncate(roots);
        if !keep? { return Ok(false); }
    }
    Ok(true)
}

#[rustfmt::skip]
#[optimize(size)]
fn start_record_keys(vm: &mut Vm, host: Host<'_>, record: &SetRecord) -> R<(Value, Value)> {
    let iterator = vm.call_value(record.keys, record.object, &[], host)?;
    if iterator.as_object().is_none() {
        return Err(err(ErrorKind::TypeError, "Set-like keys did not return an object"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(iterator);
        let next = weak::iterator_next(vm, host, iterator)?;
        Ok((iterator, next))
    })
}

#[rustfmt::skip]
#[optimize(size)]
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
#[optimize(size)]
fn scan_record_keys(vm: &mut Vm, host: Host<'_>, record: &SetRecord, f: impl FnMut(&mut Vm, Host<'_>, Value) -> R<bool>) -> R<()> {
    with_roots(vm, |vm| {
        let (iterator, next) = start_record_keys(vm, host, record)?;
        scan_keys_iterator(vm, host, iterator, next, f)
    })
}

#[rustfmt::skip]
#[optimize(size)]
pub(super) fn set_union(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this_id = set_this_id(vm, this, "Set.prototype.union")?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let record = set_record(vm, host, arg(args, 0))?;
        let (iterator, next) = start_record_keys(vm, host, &record)?;
        vm.root_temp(iterator);
        vm.root_temp(next);
        let (result, out_id) = copy_set(vm, host, this_id)?;
        scan_keys_iterator(vm, host, iterator, next, |vm, _, value| {
            let out_payload = vm.heap.header(out_id).payload as u32;
            set_add_obj(vm, out_id, out_payload, value);
            Ok(true)
        })?;
        Ok(result)
    })
}

#[rustfmt::skip]
#[optimize(size)]
pub(super) fn set_intersection(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this_id = set_this_id(vm, this, "Set.prototype.intersection")?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let record = set_record(vm, host, arg(args, 0))?;
        let (result, out_id) = result_set(vm, host, SetData::default())?;
        let payload = vm.heap.header(this_id).payload as u32;
        if (size::<Value>(vm, payload) as f64) <= record.size {
            for_each_live_set(vm, this_id, |vm, value| {
                if record_has(vm, host, &record, value)? {
                    let out_payload = vm.heap.header(out_id).payload as u32;
                    set_add_obj(vm, out_id, out_payload, value);
                }
                Ok(true)
            })?;
        } else {
            let (iterator, next) = start_record_keys(vm, host, &record)?;
            vm.root_temp(iterator);
            vm.root_temp(next);
            scan_keys_iterator(vm, host, iterator, next, |vm, _, value| {
                let payload = vm.heap.header(this_id).payload as u32;
                if has_entry::<Value>(vm, payload, value) {
                    let out_payload = vm.heap.header(out_id).payload as u32;
                    set_add_obj(vm, out_id, out_payload, value);
                }
                Ok(true)
            })?;
        }
        Ok(result)
    })
}

#[rustfmt::skip]
#[optimize(size)]
pub(super) fn set_difference(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this_id = set_this_id(vm, this, "Set.prototype.difference")?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let record = set_record(vm, host, arg(args, 0))?;
        let (result, out_id) = copy_set(vm, host, this_id)?;
        let payload = vm.heap.header(this_id).payload as u32;
        if (size::<Value>(vm, payload) as f64) <= record.size {
            for_each_live_set(vm, out_id, |vm, value| {
                if record_has(vm, host, &record, value)? {
                    let out_payload = vm.heap.header(out_id).payload as u32;
                    remove::<Value>(vm, out_payload, value);
                }
                Ok(true)
            })?;
        } else {
            scan_record_keys(vm, host, &record, |vm, _, value| {
                let out_payload = vm.heap.header(out_id).payload as u32;
                remove::<Value>(vm, out_payload, value);
                Ok(true)
            })?;
        }
        Ok(result)
    })
}

#[rustfmt::skip]
#[optimize(size)]
pub(super) fn set_symmetric_difference(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this_id = set_this_id(vm, this, "Set.prototype.symmetricDifference")?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let record = set_record(vm, host, arg(args, 0))?;
        let (iterator, next) = start_record_keys(vm, host, &record)?;
        vm.root_temp(iterator);
        vm.root_temp(next);
        let (result, out_id) = copy_set(vm, host, this_id)?;
        scan_keys_iterator(vm, host, iterator, next, |vm, _, value| {
            let payload = vm.heap.header(this_id).payload as u32;
            let out_payload = vm.heap.header(out_id).payload as u32;
            if has_entry::<Value>(vm, payload, value) { remove::<Value>(vm, out_payload, value); } else { set_add_obj(vm, out_id, out_payload, value); }
            Ok(true)
        })?;
        Ok(result)
    })
}

#[rustfmt::skip]
#[optimize(size)]
pub(super) fn set_is_subset_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this_id = set_this_id(vm, this, "Set.prototype.isSubsetOf")?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let record = set_record(vm, host, arg(args, 0))?;
        let payload = vm.heap.header(this_id).payload as u32;
        if (size::<Value>(vm, payload) as f64) > record.size { return Ok(FALSE); }
        let subset = for_each_live_set(vm, this_id, |vm, value| record_has(vm, host, &record, value))?;
        Ok(bool_value(subset))
    })
}

#[rustfmt::skip]
#[optimize(size)]
pub(super) fn set_is_superset_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this_id = set_this_id(vm, this, "Set.prototype.isSupersetOf")?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let record = set_record(vm, host, arg(args, 0))?;
        let payload = vm.heap.header(this_id).payload as u32;
        if (size::<Value>(vm, payload) as f64) < record.size { return Ok(FALSE); }
        let mut result = TRUE;
        scan_record_keys(vm, host, &record, |vm, _, value| {
            let payload = vm.heap.header(this_id).payload as u32;
            if !has_entry::<Value>(vm, payload, value) { result = FALSE; return Ok(false); }
            Ok(true)
        })?;
        Ok(result)
    })
}

#[rustfmt::skip]
#[optimize(size)]
pub(super) fn set_is_disjoint_from(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this_id = set_this_id(vm, this, "Set.prototype.isDisjointFrom")?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let record = set_record(vm, host, arg(args, 0))?;
        let payload = vm.heap.header(this_id).payload as u32;
        if (size::<Value>(vm, payload) as f64) <= record.size {
            let disjoint = for_each_live_set(vm, this_id, |vm, value| Ok(!record_has(vm, host, &record, value)?))?;
            return Ok(bool_value(disjoint));
        }
        let mut disjoint = TRUE;
        scan_record_keys(vm, host, &record, |vm, _, value| {
            let payload = vm.heap.header(this_id).payload as u32;
            if has_entry::<Value>(vm, payload, value) { disjoint = FALSE; return Ok(false); }
            Ok(true)
        })?;
        Ok(disjoint)
    })
}
