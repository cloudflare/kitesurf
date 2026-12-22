// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Array-facing glue for V8-parity PowerSort: element collection, writeback, and comparison.

use core::cmp::Ordering;

use super::*;
use crate::builtins::convert::to_string_value;
use crate::builtins::sort::power_sort_values;
use crate::value::StringId;

pub(super) fn sort_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    comparator: Value,
) -> R<()> {
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let mut values: Vec<Value> = Vec::new();
        let (len, undefined_count) = collect(vm, host, target, &mut values)?;
        sort_defined_values(vm, host, &mut values, comparator)?;
        write_sorted_values(vm, host, target, len, &values, undefined_count)
    })
}

/// Roots all values and leaves the undefined ones out, which always go last. The result is the
/// length of `target` and the number of those.
#[inline(never)]
fn collect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    values: &mut Vec<Value>,
) -> R<(u64, u64)> {
    let len = length_of(vm, host, target)?;
    let mut undefined_count = 0;
    for index in 0..len {
        match present_at(vm, host, target, index)? {
            None => {}
            Some(value) if value.is_undefined() => undefined_count += 1,
            Some(value) => {
                vm.root_temp(value);
                values.push(value);
            }
        }
    }
    Ok((len, undefined_count))
}

/// Sorts rooted values, none of them undefined, in the order in which V8 compares them.
pub(super) fn sort_defined_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut [Value],
    comparator: Value,
) -> R<()> {
    if comparator.is_undefined() {
        return sort_by_text(vm, host, values);
    }
    sort_by_function(vm, host, values, comparator)
}

/// Kept apart from the ways that need no function, because a comparator can sort in turn. Then
/// this frame is on the stack once for every level.
#[inline(never)]
fn sort_by_function(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut [Value],
    comparator: Value,
) -> R<()> {
    let this = Value::UNDEFINED;
    with_callback(vm, host, comparator, this, |vm, host, comparator| {
        power_sort_values(values, |left, right| {
            compare_sort(vm, host, comparator, left, right)
        })
    })
}

#[inline(never)]
fn sort_by_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, values: &mut [Value]) -> R<()> {
    if values
        .iter()
        .any(|value| value.is_object() || value.is_symbol())
    {
        return power_sort_values(values, |left, right| {
            compare_default_sort(vm, host, left, right)
        });
    }
    sort_primitives_by_text(vm, host, values)
}

/// Converting a primitive runs no page code, so each value is converted once.
fn sort_primitives_by_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut [Value],
) -> R<()> {
    if values.len() < 2 {
        return Ok(());
    }
    let mut entries = Vec::with_capacity(values.len());
    for &value in values.iter() {
        entries.push((sort_text(vm, host, value)?, value));
    }
    let strings = &vm.heap.strings;
    entries.sort_by(|left, right| array_ops::str_cmp(strings, left.0, right.0));
    for (slot, (_, value)) in values.iter_mut().zip(entries) {
        *slot = value;
    }
    Ok(())
}

/// The flattened and rooted text of a value.
fn sort_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<StringId> {
    let text = to_string_value(vm, host, value)?;
    vm.root_temp(text);
    let id = text
        .as_string()
        .ok_or_else(|| err(ErrorKind::TypeError, "string conversion failed"))?;
    vm.heap.strings.flatten(id);
    Ok(id)
}

fn compare_default_sort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    left: Value,
    right: Value,
) -> R<Ordering> {
    with_roots(vm, |vm| {
        let left = sort_text(vm, host, left)?;
        let right = sort_text(vm, host, right)?;
        Ok(array_ops::str_cmp(&vm.heap.strings, left, right))
    })
}

#[inline]
fn compare_sort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    comparator: &Callback,
    left: Value,
    right: Value,
) -> R<Ordering> {
    vm.charge_work(ELEMENT_ACCESS_WORK)?;
    let result = comparator.call(vm, host, [left, right])?;
    if let Some(order) = result.as_i32() {
        return Ok(order.cmp(&0));
    }
    order_of(vm, host, result)
}

#[inline(never)]
fn order_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, result: Value) -> R<Ordering> {
    let number = to_num(vm, host, result)?;
    if number.is_nan() || number == 0.0 {
        return Ok(Ordering::Equal);
    }
    Ok(if number < 0.0 {
        Ordering::Less
    } else {
        Ordering::Greater
    })
}

#[inline(never)]
fn write_sorted_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u64,
    values: &[Value],
    undefined_count: u64,
) -> R<()> {
    let undefined_end = values.len() as u64 + undefined_count;
    if let Some(id) = target.as_object().filter(|&id| {
        dense_mutable(vm, id)
            && !super::generic::elements_have_holes(vm, id)
            && u64::from(array_len(vm, id)) == len
    }) && let Ok(len32) = u32::try_from(len)
        && undefined_end == len
    {
        let mut full: Vec<Value> = Vec::with_capacity(len32.min(4096) as usize);
        full.extend_from_slice(values);
        full.resize(len32 as usize, Value::UNDEFINED);
        crate::builtins::set_array_values(vm, id, &full);
        return Ok(());
    }
    for (index, &value) in values.iter().enumerate() {
        put_at(vm, host, target, index as u64, value)?;
    }
    for index in values.len() as u64..undefined_end {
        put_at(vm, host, target, index, Value::UNDEFINED)?;
    }
    for index in undefined_end..len {
        delete_at(vm, host, target, index)?;
    }
    Ok(())
}
