// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Array-facing glue for V8-parity PowerSort: element collection, writeback, and comparison.

use core::cmp::Ordering;

use super::*;
use crate::builtins::convert::to_string_value;
use crate::builtins::sort::{OrderStep, power_sort_values};
use crate::heap::DenseView;
use crate::value::StringId;

pub(super) fn sort_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    comparator: Value,
) -> R<()> {
    with_roots(vm, |vm| {
        vm.root_temp(target);
    let Some(dense) = vm.heap.elements.get_dense(elements) else {
    if dense.len() as u64 != len {
    let (values, undefined_count, root) = match dense {
        DenseView::Empty => (Vec::new(), 0, false),
        DenseView::I32(data) => {
        DenseView::F64(data) => {
        DenseView::Values(data) => {
                    values.push(value);
                }
            }
        }
}

/// Collects rooted defined values plus the count of `undefined` entries.
pub(super) fn collect_sortable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    len: u64,
    skip_holes: bool,
) -> R<(Vec<Value>, u64)> {
    let mut values: Vec<Value> = Vec::with_capacity(len.min(4096) as usize);
    let mut undefined_count: u64 = 0;
    for index in 0..len {
        let found = if skip_holes {
            present_at(vm, host, source, index)?
        } else {
            Some(get_at(vm, host, source, index)?)
        };
        let Some(value) = found else {
            continue;
        };
        if value.is_undefined() {
            undefined_count += 1;
        } else {
            vm.root_temp(value);
            values.push(value);
        }
    }
    Ok((values, undefined_count))
}

/// Sorts rooted values, none of them undefined, in the order in which V8 compares them.
pub(super) fn sort_defined_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    comparator: Value,
) -> R<()> {
    if !comparator.is_undefined() {
    }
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

    values: &mut Vec<Value>,
    with_callback_dyn(vm, host, comparator, this, &mut |vm, host, comparator| {
        power_sort_values(values, |left, right| {
            match comparator.order_step(vm, host, left, right, &mut error) {
                OrderStep::Less => Ok(Ordering::Less),
                OrderStep::NotLess => Ok(Ordering::Greater),
                OrderStep::Error => Err(error
                    .take()
                    .unwrap_or_else(|| err(ErrorKind::InternalError, "sort comparator failed"))),
            }
        })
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
    let order = array_ops::sort_indices_stable(entries.len(), |left, right| {
        array_ops::str_cmp(strings, entries[left].0, entries[right].0)
    });
    for (slot, &index) in values.iter_mut().zip(&order) {
        *slot = entries[index].1;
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

fn write_sorted_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u64,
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
