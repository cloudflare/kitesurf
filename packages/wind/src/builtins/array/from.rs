// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Array.from` and `Array.of` constructors over iterables and array-likes.

use super::*;
use alloc::vec::Vec;

use crate::builtins::array_with_len;
use crate::vm::{NATIVE_WORK_PER_STEP, advance_builtin, construct_value_inner, value_is_constructor};

/// Native stack units array-like collection charges while it runs page code. One unit is the
/// guarded call's own; the rest is added to the budget so nested calls keep their own price.
pub(crate) const ARRAY_LIKE_WEIGHT: u32 = 3;

pub(super) fn array_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let items = arg(args, 0);
    if items.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "Array.from requires an array-like or iterable object",
        ));
    }
    let mapfn = arg(args, 1);
    if !mapfn.is_undefined() {
        require_callable(vm, mapfn)?;
    }
    let this_arg = arg(args, 2);
    let plain_target =
        this.as_object() == vm.intrinsics.array_ctor || !value_is_constructor(vm, this)?;
    if mapfn.is_undefined() && plain_target {
        if can_collect_plain(vm, items) {
            let collected = with_roots(vm, |vm| {
                vm.root_temp(items);
                crate::vm::collect_plain(vm, host, items)
            })?;
            if let Some(array) = collected {
                return Ok(array);
            }
        }
        return from_plain_unmapped(vm, host, items, this);
    }
    if let Some(set_id) = items.as_object()
        && !mapfn.is_undefined()
        && plain_target
        && crate::vm::is_plain_set(vm, set_id)
    {
        return from_plain_set_mapped(vm, host, items, set_id, mapfn, this_arg);
    }
    with_roots(vm, |vm| {
        vm.root_temp(items);
        vm.root_temp(mapfn);
        vm.root_temp(this_arg);
        vm.root_temp(this);
        let iterator_atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let method = get_property(vm, host, items, iterator_atom)?;
        if !method.is_nullish() && !is_callable(vm, method) {
            return Err(err(
                ErrorKind::TypeError,
                "iterator method is not a function",
            ));
        }
        if !method.is_nullish() {
            vm.root_temp(method);
            let target = if value_is_constructor(vm, this)? {
                construct_value_inner(vm, host, this, &[])?
            } else {
                array_with_len(vm, 0)?
            };
            vm.root_temp(target);
            let iterator = vm.call_value(method, items, &[], host)?;
            vm.root_temp(iterator);
            from_iterable(vm, host, iterator, mapfn, this_arg, target)?;
            return Ok(target);
        }
        from_array_like(vm, host, items, mapfn, this_arg, this)
    })
}

/// Rejects ordinary objects without elements or built-in iterator shapes so custom iterables
/// skip `collect_plain`'s five built-in checks before entering the iterator protocol.
#[inline(always)]
pub(crate) fn can_collect_plain(vm: &Vm, items: Value) -> bool {
    let Some(id) = items.as_object() else {
        return items.as_string().is_some();
    };
    let header = vm.heap.header(id);
    header.kind != crate::heap::ObjectKind::Ordinary
        || header.shape == crate::value::ShapeId::DICT
        || Some(header.shape) == vm.intrinsics.array_iterator_shape
        || header.elements.is_some()
}

/// Handles unmapped `Array.from(items)` for a plain target after `collect_plain` did not
/// apply, so `start_array_from` avoids falling back through `call_native_slow`.
#[inline(never)]
pub(crate) fn from_plain_unmapped(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: Value,
    this: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(items);
        vm.root_temp(this);
        let iterator_atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let method = get_property(vm, host, items, iterator_atom)?;
        if !method.is_nullish() && !is_callable(vm, method) {
            return Err(err(
                ErrorKind::TypeError,
                "iterator method is not a function",
            ));
        }
        if !method.is_nullish() {
            vm.root_temp(method);
            let iterator = vm.call_value(method, items, &[], host)?;
            vm.root_temp(iterator);
            if !iterator.is_object() {
                return Err(err(ErrorKind::TypeError, "iterator is not an object"));
            }
            let next = get_property(vm, host, iterator, Atom::NEXT)?;
            if !is_callable(vm, next) {
                return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
            }
            vm.root_temp(next);
            let mut out = Vec::new();
            if crate::vm::collect_js_iterator(vm, host, iterator, next, &mut out)? {
                let kind = array_ops::kind_from_values_owned(out);
                // `new_array` allocates the array after its elements, so values in `kind`
                // must stay rooted here even if `collect_js_iterator` popped its roots.
                root_kind_values(vm, &kind);
                return Ok(crate::vm::new_array(vm, kind));
            }
            let target = array_with_len(vm, 0)?;
            vm.root_temp(target);
            from_iterable_loop(
                vm,
                host,
                iterator,
                next,
                Value::UNDEFINED,
                Value::UNDEFINED,
                target,
            )?;
            return Ok(target);
        }
        from_array_like(vm, host, items, Value::UNDEFINED, Value::UNDEFINED, this)
    })
}

pub(crate) fn from_plain_set_mapped(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: Value,
    set_id: ObjectId,
    mapfn: Value,
    this_arg: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(items);
        vm.root_temp(mapfn);
        vm.root_temp(this_arg);
        let init_cap = {
            let payload = vm.heap.header(set_id).payload as u32;
            vm.heap.sets.get_raw(payload).map_or(0, |table| table.len())
        };
        if init_cap == 0 {
            return array_with_len(vm, 0);
        }
        let target = crate::vm::new_array(
            vm,
            ElementsKind::PackedValues(Vec::with_capacity(init_cap.min(1024))),
        );
        vm.root_temp(target);
        let target_id = target.as_object().expect("array");
        let elements_id = vm.heap.elements_of(target_id).expect("packed elements");
        with_callback_dyn(vm, host, mapfn, this_arg, &mut |vm, host, mapper| {
            let mut cursor = 0u64;
            let mut index = 0u64;
            loop {
                let roots = vm.heap.roots.len();
                vm.charge_work(NATIVE_WORK_PER_STEP)?;
                let payload = vm.heap.header(set_id).payload as u32;
                let Some(value) = crate::builtins::collections::keyed::next_entry::<Value>(
                    vm,
                    payload,
                    &mut cursor,
                ) else {
                    return Ok(());
                };
                let mapped = match mapper.call(vm, host, &[value, index_key(index)]) {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        close_plain_set_on_error(vm, host, items, cursor, &error);
                        return Err(error);
                    }
                };
                let stored = index < u64::from(MAX_DENSE_ARRAY_LEN)
                    && vm
                        .heap
                        .fill_or_append_element(elements_id, index as u32, mapped)
                        == Some(true);
                if !stored {
                    vm.root_temp(mapped);
                    if let Err(error) =
                        create_data_property_or_throw(vm, host, target, index, mapped)
                    {
                        close_plain_set_on_error(vm, host, items, cursor, &error);
                        return Err(error);
                    }
                }
                vm.heap.roots.truncate(roots);
                index = index
                    .checked_add(1)
                    .ok_or_else(|| err(ErrorKind::RangeError, "Invalid array length"))?;
            }
        })?;
        Ok(target)
    })
}

#[cold]
#[inline(never)]
fn close_plain_set_on_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: Value,
    cursor: u64,
    error: &crate::error::JsError,
) {
    if crate::vm::sets_are_intact(vm) {
        return;
    }
    let thrown = vm.take_thrown_value(error);
    vm.root_temp(thrown.unwrap_or(Value::UNDEFINED));
    let iterator = crate::builtins::collections::keyed::set_iterator_at(vm, items, cursor);
    vm.root_temp(iterator);
    if let Ok(method) = get_property(vm, host, iterator, Atom::RETURN)
        && is_callable(vm, method)
    {
        let _ = vm.call_value(method, iterator, &[], host);
    }
    if let Some(value) = thrown {
        vm.record_thrown_value(error.clone(), value);
    }
}

#[optimize(size)]
fn close_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    error: &crate::error::JsError,
) {
    let thrown = vm.take_thrown_value(error);
    vm.root_temp(thrown.unwrap_or(Value::UNDEFINED));
    let return_atom = Atom::RETURN;
    if let Ok(method) = get_property(vm, host, iterator, return_atom)
        && is_callable(vm, method)
    {
        let _ = vm.call_value(method, iterator, &[], host);
    }
    if let Some(value) = thrown {
        vm.record_thrown_value(error.clone(), value);
    }
}

#[optimize(size)]
fn next_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
) -> R<Option<Value>> {
    if let Some(item) = advance_builtin(vm, host, iterator, next)? {
        return Ok(item);
    }
    let step = vm.call_value(next, iterator, &[], host)?;
    if !step.is_object() {
        return Err(err(
            ErrorKind::TypeError,
            "iterator result is not an object",
        ));
    }
    vm.root_temp(step);
    let done = crate::vm::step_property(vm, host, step, Atom::DONE)?;
    if to_bool(vm, done) {
        return Ok(None);
    }
    crate::vm::step_property(vm, host, step, Atom::VALUE).map(Some)
}

#[optimize(size)]
fn set_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, length: u64) -> R<()> {
    let length = Value::from_number(length as f64);
    if set_property(vm, host, target, Atom::LENGTH, length, true)? {
        return Ok(());
    }
    Err(err(ErrorKind::TypeError, "cannot set array length"))
}

#[optimize(size)]
fn construct_with_len(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    len: u64,
) -> R<Value> {
    if value_is_constructor(vm, this)? {
        return construct_value_inner(vm, host, this, &[Value::from_number(len as f64)]);
    }
    let len = u32::try_from(len).map_err(|_| err(ErrorKind::RangeError, "Invalid array length"))?;
    array_with_len(vm, len)
}

#[optimize(size)]
fn with_mapper<T>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mapfn: Value,
    this_arg: Value,
    body: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, Option<&Callback>) -> R<T>,
) -> R<T> {
    let mut body = Some(body);
    let mut out = None;
    with_callback_dyn(vm, host, mapfn, this_arg, &mut |vm, host, mapper| {
        if let Some(run) = body.take() {
            if mapfn.is_undefined() {
                out = Some(run(vm, host, None)?);
            } else {
                let Some(guard) = crate::vm::NativeCallGuard::enter_weighted(vm, 2) else {
                    return Err(err(
                        ErrorKind::RangeError,
                        "Maximum call stack size exceeded",
                    ));
                };
                out = Some(run(&mut *guard.vm, host, Some(mapper))?);
            }
        }
        Ok(())
    })?;
    out.ok_or_else(|| err(ErrorKind::InternalError, "callback body did not run"))
}

#[optimize(size)]
fn from_iterable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    mapfn: Value,
    this_arg: Value,
    target: Value,
) -> R<()> {
    if !iterator.is_object() {
        return Err(err(ErrorKind::TypeError, "iterator is not an object"));
    }
    let next = get_property(vm, host, iterator, Atom::NEXT)?;
    if !is_callable(vm, next) {
        return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
    }
    vm.root_temp(next);
    from_iterable_loop(vm, host, iterator, next, mapfn, this_arg, target)
}

#[optimize(size)]
fn from_iterable_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
    mapfn: Value,
    this_arg: Value,
    target: Value,
) -> R<()> {
    with_mapper(vm, host, mapfn, this_arg, |vm, host, mapper| {
        let mut index = 0u64;
        loop {
            let roots = vm.heap.roots.len();
            vm.charge_work(NATIVE_WORK_PER_STEP)?;
            let Some(value) = next_item(vm, host, iterator, next)? else {
                return set_length(vm, host, target, index);
            };
            if let Err(error) = store_mapped(vm, host, mapper, target, index, value) {
                close_iterator(vm, host, iterator, &error);
                return Err(error);
            }
            vm.heap.roots.truncate(roots);
            index = index
                .checked_add(1)
                .ok_or_else(|| err(ErrorKind::RangeError, "Invalid array length"))?;
        }
    })
}

fn with_array_like_weight<T>(vm: &mut Vm, run: impl FnOnce(&mut Vm) -> R<T>) -> R<T> {
    let guard = crate::vm::StackWeightGuard::enter(vm, ARRAY_LIKE_WEIGHT - 1);
    run(&mut *guard.vm)
}

#[optimize(size)]
fn from_array_like(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: Value,
    mapfn: Value,
    this_arg: Value,
    this: Value,
) -> R<Value> {
    let len = with_array_like_weight(vm, |vm| length_of(vm, host, items))?;
    let target = construct_with_len(vm, host, this, len)?;
    vm.root_temp(target);
    with_mapper(vm, host, mapfn, this_arg, |vm, host, mapper| {
        for index in 0..len {
            if vm.fuel != u64::MAX {
                vm.charge_work(NATIVE_WORK_PER_STEP - crate::vm::ELEMENT_ACCESS_WORK)?;
            }
            let roots = vm.heap.roots.len();
            let value = with_array_like_weight(vm, |vm| value_at(vm, host, items, index))?;
            store_mapped(vm, host, mapper, target, index, value)?;
            vm.heap.roots.truncate(roots);
        }
        Ok(())
    })?;
    set_length(vm, host, target, len)?;
    Ok(target)
}

/// Stores what the function makes of `value`, or `value` itself without one. The result stays
/// rooted for the caller, because defining it can run code of the page.
#[inline]
fn store_mapped(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mapper: Option<&Callback>,
    target: Value,
    index: u64,
    value: Value,
) -> R<()> {
    let mapped = match mapper {
        Some(mapper) => mapper.call(vm, host, &[value, index_key(index)])?,
        None => value,
    };
    vm.root_temp(mapped);
    create_data_property_or_throw(vm, host, target, index, mapped)
}

#[cfg(test)]
#[path = "from_tests.rs"]
mod tests;
