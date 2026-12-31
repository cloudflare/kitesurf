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
    if !mapfn.is_undefined() && plain_target {
        return from_plain_mapped(vm, host, items, mapfn, this_arg, this);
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
        || Some(header.shape) == vm.intrinsics.collection_iterator_shape
        || Some(header.shape) == vm.intrinsics.array_iterator_shape
        || Some(header.shape) == vm.intrinsics.sloppy_arguments_shape
        || vm.heap.elements_of(id).is_some()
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
        if let Some(id) = items.as_object()
            && !can_collect_plain(vm, items)
        {
            match crate::vm::collect_custom_iterable_to_array(vm, host, items, id)? {
                crate::vm::CustomCollect::Array(array) => return Ok(array),
                crate::vm::CustomCollect::Fallback(iterator, next) => {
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
                crate::vm::CustomCollect::None => {}
            }
        }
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

fn cursor_of(value: Value) -> Option<u64> {
    if let Some(int) = value.as_i32() {
        return u64::try_from(int).ok();
    }
    value.is_f64().then(|| value.as_f64_unchecked() as u64)
}

fn encode_cursor(cursor: u64) -> Value {
    i32::try_from(cursor).map_or_else(|_| Value::from_f64(cursor as f64), Value::from_i32)
}

pub(crate) fn from_set_iterator_mapped(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    iter_id: ObjectId,
    mapfn: Value,
    this_arg: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(iterator);
        vm.root_temp(mapfn);
        vm.root_temp(this_arg);
        let position = vm.heap.inline_value(iter_id, 1);
        if cursor_of(position).is_none() {
            return array_with_len(vm, 0);
        }
        let target_set = vm.heap.inline_value(iter_id, 0);
        let Some(set_id) = target_set.as_object() else {
            return array_with_len(vm, 0);
        };
        let init_cap = {
            let payload = vm.heap.header(set_id).payload as u32;
            vm.heap.sets.get_raw(payload).map_or(0, |table| table.len())
        };
        if init_cap == 0 {
            vm.heap.set_inline_primitive(iter_id, 1, Value::UNDEFINED);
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
            let Some(guard) = crate::vm::NativeCallGuard::enter_weighted(vm, 2) else {
                return Err(err(
                    ErrorKind::RangeError,
                    "Maximum call stack size exceeded",
                ));
            };
            let vm = &mut *guard.vm;
            let mut index = 0u64;
            loop {
                let roots = vm.heap.roots.len();
                vm.charge_work(NATIVE_WORK_PER_STEP)?;
                let value = if vm.heap.header(iter_id).shape != ShapeId::DICT {
                    let Some(mut cursor) = cursor_of(vm.heap.inline_value(iter_id, 1)) else {
                        return Ok(());
                    };
                    let payload = vm.heap.header(set_id).payload as u32;
                    let Some(value) = crate::builtins::collections::keyed::next_entry::<Value>(
                        vm,
                        payload,
                        &mut cursor,
                    ) else {
                        vm.heap.set_inline_primitive(iter_id, 1, Value::UNDEFINED);
                        return Ok(());
                    };
                    vm.heap
                        .set_inline_primitive(iter_id, 1, encode_cursor(cursor));
                    value
                } else {
                    let Some(value) =
                        crate::builtins::collections::set_iterator_step(vm, iterator)?
                    else {
                        return Ok(());
                    };
                    value
                };
                let mapped = match mapper.call(vm, host, &[value, index_key(index)]) {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        let intact = crate::vm::sets_are_intact(vm)
                            && Some(vm.heap.header(iter_id).shape)
                                == vm.intrinsics.collection_iterator_shape;
                        if !intact {
                            close_iterator(vm, host, iterator, &error);
                        }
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
                        let intact = crate::vm::sets_are_intact(vm)
                            && Some(vm.heap.header(iter_id).shape)
                                == vm.intrinsics.collection_iterator_shape;
                        if !intact {
                            close_iterator(vm, host, iterator, &error);
                        }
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

/// Runs mapped `Array.from` over an opened iterator without the size-optimized loop,
/// reusing cached next callbacks, `advance_builtin`, and dense append storage.
fn from_iterable_mapped_fast(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
    mapfn: Value,
    this_arg: Value,
) -> R<Value> {
    let target = crate::vm::new_array(vm, ElementsKind::PackedValues(Vec::new()));
    vm.root_temp(target);
    let target_id = target.as_object().expect("array");
    let elements_id = vm.heap.elements_of(target_id).expect("packed elements");
    with_callback_dyn(vm, host, mapfn, this_arg, &mut |vm, host, mapper| {
        let Some(guard) = crate::vm::NativeCallGuard::enter_weighted(vm, 2) else {
            return Err(err(
                ErrorKind::RangeError,
                "Maximum call stack size exceeded",
            ));
        };
        with_callback_dyn(
            &mut *guard.vm,
            host,
            next,
            iterator,
            &mut |vm, host, next_cb| {
                let mut index = 0u64;
                let mut fell_back = false;
                loop {
                    let roots = vm.heap.roots.len();
                    vm.charge_work(NATIVE_WORK_PER_STEP)?;
                    let value = match advance_builtin(vm, host, iterator, next)? {
                        Some(Some(value)) => value,
                        Some(None) => break,
                        None => {
                            let step = next_cb.call(vm, host, &[])?;
                            let Some(step_id) = step.as_object() else {
                                return Err(err(
                                    ErrorKind::TypeError,
                                    "iterator result is not an object",
                                ));
                            };
                            if Some(vm.heap.header(step_id).shape)
                                == vm.intrinsics.iter_result_shape
                            {
                                let done = vm.heap.inline_value(step_id, 1);
                                if to_bool(vm, done) {
                                    break;
                                }
                                vm.heap.inline_value(step_id, 0)
                            } else {
                                vm.root_temp(step);
                                let done = crate::vm::step_property(vm, host, step, Atom::DONE)?;
                                if to_bool(vm, done) {
                                    break;
                                }
                                crate::vm::step_property(vm, host, step, Atom::VALUE)?
                            }
                        }
                    };
                    let mapped = match mapper.call(vm, host, &[value, index_key(index)]) {
                        Ok(mapped) => mapped,
                        Err(error) => {
                            close_iterator(vm, host, iterator, &error);
                            return Err(error);
                        }
                    };
                    let stored = !fell_back
                        && index < u64::from(MAX_DENSE_ARRAY_LEN)
                        && vm
                            .heap
                            .fill_or_append_element(elements_id, index as u32, mapped)
                            == Some(true);
                    if !stored {
                        fell_back = true;
                        vm.root_temp(mapped);
                        if let Err(error) =
                            create_data_property_or_throw(vm, host, target, index, mapped)
                        {
                            close_iterator(vm, host, iterator, &error);
                            return Err(error);
                        }
                    }
                    vm.heap.roots.truncate(roots);
                    index = index
                        .checked_add(1)
                        .ok_or_else(|| err(ErrorKind::RangeError, "Invalid array length"))?;
                }
                if fell_back {
                    set_length(vm, host, target, index)?;
                }
                Ok(())
            },
        )
    })?;
    Ok(target)
}

pub(crate) fn from_plain_mapped(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: Value,
    mapfn: Value,
    this_arg: Value,
    this: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(items);
        vm.root_temp(mapfn);
        vm.root_temp(this_arg);
        vm.root_temp(this);
        let iterator_atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let method = get_property(vm, host, items, iterator_atom)?;
        if method.is_nullish() {
            return from_array_like(vm, host, items, mapfn, this_arg, this);
        }
        if !is_callable(vm, method) {
            return Err(err(
                ErrorKind::TypeError,
                "iterator method is not a function",
            ));
        }
        vm.root_temp(method);
        let iterator = vm.call_value(method, items, &[], host)?;
        vm.root_temp(iterator);
        if !iterator.is_object() {
            return Err(err(ErrorKind::TypeError, "iterator is not an object"));
        }
        let iter_id = iterator.as_object().expect("checked object");
        let iter_header = vm.heap.header(iter_id);
        let is_set_values = iter_header.kind == ObjectKind::Ordinary
            && iter_header.shape != ShapeId::DICT
            && iter_header.aux_u32 == crate::builtins::collections::weak::SET_VALUES;
        if is_set_values
            && Some(iter_header.shape) == vm.intrinsics.collection_iterator_shape
            && iter_header.proto == vm.intrinsics.set_iterator.proto
            && crate::vm::sets_are_intact(vm)
        {
            return from_set_iterator_mapped(vm, host, iterator, iter_id, mapfn, this_arg);
        }
        let next = get_property(vm, host, iterator, Atom::NEXT)?;
        if !is_callable(vm, next) {
            return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
        }
        if is_set_values
            && vm.heap.header(iter_id).shape != ShapeId::DICT
            && next.as_object() == vm.intrinsics.set_iterator.next
        {
            return from_set_iterator_mapped(vm, host, iterator, iter_id, mapfn, this_arg);
        }
        vm.root_temp(next);
        let mut close_on_err = false;
        match crate::vm::map_js_iterator(
            vm,
            host,
            iterator,
            next,
            mapfn,
            this_arg,
            &mut close_on_err,
        ) {
            Ok(Some(array)) => return Ok(array),
            Err(error) => {
                if close_on_err {
                    close_iterator(vm, host, iterator, &error);
                }
                return Err(error);
            }
            Ok(None) => {}
        }
        from_iterable_mapped_fast(vm, host, iterator, next, mapfn, this_arg)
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
mod tests {
    use alloc::format;
    use alloc::string::ToString;

    use crate::error::ErrorKind;

    #[test]
    fn huge_array_lengths_and_indices_avoid_dense_allocation() {
        assert_eq!(
            crate::eval_fresh("new Array(4294967295).length").expect("length"),
            "4294967295"
        );
        assert_eq!(
            crate::eval_fresh("let a = []; a[4294967294] = 1; a[4294967294]").expect("index"),
            "1"
        );
        assert_eq!(
            crate::eval_fresh("let a = []; a[4294967294] = 1; a.length").expect("length"),
            "4294967295"
        );
        assert_eq!(
            crate::eval_fresh("Object.defineProperty([], 'length', { value: 4294967295 }).length")
                .expect("define length"),
            "4294967295"
        );
    }

    #[test]
    fn array_from_array_like_charges_native_stack_units() {
        use crate::DefaultHost;
        use crate::error::JsError;
        use crate::host::HostHooks;
        use crate::realm::Realm;
        use crate::value::Value;
        use crate::vm::{NativeFnPtr, Vm};
        fn probe(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(Value::from_i32(vm.stack_weight as i32))
        }
        let mut realm = Realm::new().expect("realm");
        let mut host = DefaultHost;
        let atom = realm.vm.intern("probe");
        let value = realm.vm.register_native(atom, probe as NativeFnPtr);
        realm.vm.declare_global(atom, value, true);
        let source = r#"
            globalThis.__w = 0;
            const o = { length: { valueOf: function () { globalThis.__w = probe(); return 0; } } };
            Array.from(o);
            globalThis.__w + ":" + probe()
        "#;
        let value = realm.vm.eval_source(source, &mut host).expect("eval");
        let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
            .expect("string value");
        let text = realm
            .vm
            .heap
            .strings
            .to_rust_string_lossy(text.as_string().expect("string"));
        assert_eq!(text, format!("{}:0", super::ARRAY_LIKE_WEIGHT));
    }

    #[test]
    fn array_from_iterable_and_packed_array_charge_only_their_own_guards() {
        use crate::DefaultHost;
        use crate::error::JsError;
        use crate::host::HostHooks;
        use crate::realm::Realm;
        use crate::value::Value;
        use crate::vm::{NativeFnPtr, Vm};
        fn probe(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(Value::from_i32(vm.stack_weight as i32))
        }
        let mut realm = Realm::new().expect("realm");
        let mut host = DefaultHost;
        let atom = realm.vm.intern("probe");
        let value = realm.vm.register_native(atom, probe as NativeFnPtr);
        realm.vm.declare_global(atom, value, true);
        let source = r#"
            globalThis.__w = 0;
            function* g() { yield 1; }
            Array.from(g(), (x) => { globalThis.__w = probe(); return x; });
            const iterable = globalThis.__w;
            Array.from([1], (x) => { globalThis.__w = probe(); return x; });
            iterable + ":" + globalThis.__w + ":" + probe()
        "#;
        let value = realm.vm.eval_source(source, &mut host).expect("eval");
        let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
            .expect("string value");
        let text = realm
            .vm
            .heap
            .strings
            .to_rust_string_lossy(text.as_string().expect("string"));
        assert_eq!(text, "3:3:0");
    }

    #[test]
    fn from_array_like_sets_result_length() {
        let rows: &[(&str, &str)] = &[
            (
                "function C(arg){ this.args = arguments } C.from = Array.from; var c = C.from({length: 1, 0: \"zero\"}); c.args[0] + \":\" + c.length + \":\" + c[0]",
                "1:1:zero",
            ),
            (
                "var o = Array.from.call(Object, {length: 0}); Object.getOwnPropertyNames(o).join(\",\") + \":\" + o.length",
                "length:0",
            ),
            (
                "var d = Array.from.call(Date, [\"A\", \"B\"]); [d.length, d[0], d[1]].join(\",\")",
                "2,A,B",
            ),
            (
                "function C(){ Object.preventExtensions(this) } C.from = Array.from; try { C.from({length: 1, 0: 1}); \"no\" } catch (e) { e.constructor.name }",
                "TypeError",
            ),
            (
                "var a = Array.from({length: 2, 0: 10, 1: 20}); a.join(\",\") + \":\" + a.length",
                "10,20:2",
            ),
            (
                "var o = Array.from({length: 1, 0: \"x\"}); Object.getOwnPropertyDescriptor(o, \"length\").writable",
                "true",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(
                crate::eval_fresh(source).expect("eval"),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn create_data_property_or_throw_overwrites_own_indices() {
        let rows: &[(&str, &str)] = &[
            (
                "function C(){ this[0] = 0; this[1] = 0 } C.from = Array.from; var c = C.from([10, 20]); [c[0], c[1], c.length].join(\",\")",
                "10,20,2",
            ),
            (
                "function C(){ this[0] = 0; this[1] = 0 } C.from = Array.from; var c = C.from({length: 2, 0: 10, 1: 20}); [c[0], c[1], c.length].join(\",\")",
                "10,20,2",
            ),
            (
                "var obj; function C2(){ obj = this; this[0]=this[1]=this[2]=this[3]=0; Object.preventExtensions(this) } C2.from = Array.from; try { C2.from([0,10,20,30]); \"no\" } catch (e) { [0,1,2,3].map(function(i){ return obj[i] }).join(\",\") + \" \" + e.constructor.name }",
                "0,10,20,30 TypeError",
            ),
            (
                "function C(){} C.from = Array.from; var c = C.from([1,2]); [c[0], c[1], c.length].join(\",\")",
                "1,2,2",
            ),
            (
                "function C(){ Object.defineProperty(this, \"0\", {value: 0, writable: false}) } C.from = Array.from; try { C.from([1]); \"no\" } catch (e) { e.constructor.name }",
                "TypeError",
            ),
            (
                "[1, , 3].map(function(x){ return x * 2 }).join(\",\")",
                "2,,6",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(
                crate::eval_fresh(source).expect("eval"),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn a_built_in_that_is_no_constructor_gives_an_array() {
        for receiver in [
            "Object.getPrototypeOf",
            "Iterator.prototype.map",
            "Math.max",
            "() => 1",
        ] {
            let source = format!(
                "Array.isArray(Array.from.call({receiver}, [1])) + '|' + Array.isArray(Array.of.call({receiver}, 1))"
            );
            assert_eq!(
                crate::eval_fresh(&source).as_deref(),
                Ok("true|true"),
                "{receiver}"
            );
        }
    }

    #[test]
    fn change_by_copy_rejects_huge_array_like_length() {
        let error = crate::eval_fresh("Array.prototype.toReversed.call({ length: 4294967296 })")
            .expect_err("huge length");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }

    #[test]
    fn infinite_iterator_hits_the_runtime_limit() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let error = engine
            .eval_script(
                "var it={ [Symbol.iterator](){ return { next(){ return { value:{}, done:false }; } }; } }; \
                 Array.from(it);",
            )
            .expect_err("infinite iterator");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn plain_set_spread_and_array_from_cover_values_holes_and_mutations() {
        let source = r##"
(() => {
  const out = [];
  out.push(String([...new Set()].length));
  out.push([...new Set([1, 2, 3])].join(","));
  out.push([...new Set(["a", undefined, null, NaN, -0])].map(String).join(","));
  const holed = new Set([1, 2, 3, 4]);
  holed.delete(2);
  out.push([...holed].join(",") + "/" + Array.from(holed).join(","));
  out.push([0, ...holed, 9].join(",") + "/" + ((...a) => a.join(","))(...holed));
  const clearedByLater = new Set([{ k: "x" }, { k: "y" }]);
  const later = {
    [Symbol.iterator]: function* () {
      clearedByLater.clear();
      yield { k: "z" };
    },
  };
  out.push([...clearedByLater, ...later].map((o) => o.k).join(","));
  out.push(
    Array.from(new Set()).length + "/" +
      Array.from(new Set(), () => { throw new Error("no"); }).length
  );
  out.push(
    Array.from(
      new Set(["a", "b"]),
      function (v, i) { return this.p + i + ":" + v; },
      { p: "#" }
    ).join(",")
  );
  const live = new Set([1, 2, 3]);
  const liveMapped = Array.from(live, (v, i) => {
    if (v === 1) { live.delete(2); live.add(4); }
    return i + ":" + v;
  });
  const cleared = new Set([1, 2, 3]);
  const clearedMapped = Array.from(cleared, (v) => {
    cleared.clear();
    return v;
  });
  out.push(liveMapped.join(",") + "|" + clearedMapped.join(","));
  const nonCtor = Array.from.call(() => {}, new Set([5, 6]));
  class Sub extends Array {}
  const sub = Sub.from(new Set([5, 6]));
  out.push(
    [Array.isArray(nonCtor), nonCtor.join(",")].join(":") + "/" +
      [sub instanceof Sub, sub.join(",")].join(":")
  );
  const tagged = new Set([7, 8]);
  tagged.extra = 1;
  out.push([...tagged].join(",") + "/" + Array.from(tagged).join(","));
  return out.join("|");
})()
"##;
        assert_eq!(
            crate::eval_fresh(source).expect("plain set spread"),
            concat!(
                "0|1,2,3|a,undefined,null,NaN,0|1,3,4/1,3,4|0,1,3,4,9/1,3,4|x,y,z|",
                "0/0|#0:a,#1:b|0:1,1:3,2:4|1|true:5,6/true:5,6|7,8/7,8"
            )
        );
    }

    #[test]
    fn plain_sources_are_collected_for_from_and_spread() {
        let source = r#"
(() => {
  const out = [];
  const list = ["a", "b", "c"];
  const text = "a😀b";
  out.push(Array.from(text).join(","), [...text].join(","));
  out.push(Array.from(list).join(","), [...list].join(","));
  out.push(Array.from(list.keys()).join(","), [...list.keys()].join(","));
  out.push(Array.from(list.values()).join(","), [...list.values()].join(","));
  out.push(Array.from(list.entries()).map((p) => p.join(":")).join(","));
  out.push([...list.entries()].map((p) => p.join(":")).join(","));
  const part = list.values();
  part.next();
  out.push(Array.from(part).join(","), String(part.next().done));
  const bytes = new Uint8Array([7, 8, 9]);
  out.push(Array.from(bytes).join(","), [...bytes].join(","));
  out.push((function () { return Array.from(arguments).join(",") + "|" + [...arguments].join(",") })(1, 2, 3));
  const like = { length: 2, 0: "x", 1: "y" };
  let spread = "ok";
  try { [...like]; } catch (e) { spread = e.name; }
  out.push(Array.from(like).join(","), spread);
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("plain sources"),
            concat!(
                "a,😀,b|a,😀,b|a,b,c|a,b,c|0,1,2|0,1,2|a,b,c|a,b,c|",
                "0:a,1:b,2:c|0:a,1:b,2:c|b,c|true|7,8,9|7,8,9|1,2,3|1,2,3|x,y|TypeError"
            )
        );
    }

    #[test]
    fn collected_sources_notice_patched_protocols() {
        let source = r#"
(() => {
  const out = [];
  const list = ["a", "b"];
  const savedIter = Array.prototype[Symbol.iterator];
  Array.prototype[Symbol.iterator] = function* () { yield "z"; };
  out.push(Array.from(list).join(","), [...list].join(","));
  out.push(Array.from(list.values()).join(","), [...list.entries()].length);
  Array.prototype[Symbol.iterator] = savedIter;
  const iterProto = Object.getPrototypeOf([].values());
  const savedNext = iterProto.next;
  iterProto.next = function () { const r = savedNext.call(this); r.value += "!"; return r };
  out.push(Array.from(list.values()).join(","), [...list.values()].join(","));
  iterProto.next = savedNext;
  const savedText = String.prototype[Symbol.iterator];
  String.prototype[Symbol.iterator] = function () { return ["s"][Symbol.iterator]() };
  out.push(Array.from("ab").join(","), [..."ab"].join(","));
  String.prototype[Symbol.iterator] = savedText;
  const bytes = new Uint8Array([1, 2]);
  const taProto = Object.getPrototypeOf(Object.getPrototypeOf(bytes));
  const savedTa = taProto[Symbol.iterator];
  taProto[Symbol.iterator] = function () { return [9][Symbol.iterator]() };
  out.push(Array.from(bytes).join(","), [...bytes].join(","));
  taProto[Symbol.iterator] = savedTa;
  out.push((function () {
    arguments[Symbol.iterator] = function* () { yield "p"; };
    return Array.from(arguments).join(",") + "|" + [...arguments].join(",");
  })(1, 2));
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("patched sources"),
            "z|z|a,b|2|a!,b!|a!,b!|s|s|9|9|p|p"
        );
    }

    #[test]
    fn plain_map_iterators_clone_and_fall_back_to_the_protocol() {
        let source = r#"
(() => {
  const map = new Map([["a", 1], ["b", 2], ["c", 3]]);
  const out = [];
  out.push(Array.from(map.values()).join(","));
  out.push(Array.from(map.keys()).join(","));
  out.push(Array.from(map.entries()).map((p) => p.join(":")).join(","));
  out.push(Array.from(map).map((p) => p.join(":")).join(","));
  out.push([...map.values()].join(","), [...map.keys()].join(","));
  out.push([...map.entries()].map((p) => p.join(":")).join(","));
  out.push([...map].map((p) => p.join(":")).join(","));
  const partial = map.values();
  partial.next();
  out.push(Array.from(partial).join(","), String(partial.next().done));
  const exhausted = map.keys();
  while (!exhausted.next().done) {}
  out.push(Array.from(exhausted).length, [...exhausted].length);
  const holed = new Map([[1, "x"], [2, "y"], [3, "z"]]);
  holed.delete(2);
  out.push(Array.from(holed.keys()).join(","), [...holed.values()].join(","));
  const own = new Map([[1, 2]]);
  own[Symbol.iterator] = function* () { yield [9, 9]; };
  out.push(Array.from(own.values()).join(","));
  out.push(Array.from(own).map((p) => p.join(":")).join(","), [...own].map((p) => p.join(":")).join(","));
  const over = new Map([[1, 2]]).values();
  over.next = function () { return { value: 7, done: true }; };
  out.push(Array.from(over).length);
  class Sub extends Map {}
  out.push(Array.from(new Sub([[1, 2]]).values()).join(","));
  out.push(Array.from(map.values(), (v, i) => v + i).join(","));
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("plain map"),
            concat!(
                "1,2,3|a,b,c|a:1,b:2,c:3|a:1,b:2,c:3|1,2,3|a,b,c|a:1,b:2,c:3|a:1,b:2,c:3|",
                "2,3|true|0|0|1,3|x,z|2|9:9|9:9|0|2|1,3,5"
            )
        );
    }

    #[test]
    fn plain_set_spread_and_array_from_notice_protocol_changes_and_close() {
        let source = r#"
(() => {
  const out = [];
  const own = new Set([1, 2]);
  own[Symbol.iterator] = function* () { yield 9; };
  out.push([...own].join(",") + "/" + Array.from(own).join(",") + "/" +
    Array.from(own, (x) => x + 1).join(","));
  class SubSet extends Set { *[Symbol.iterator]() { yield 8; } }
  const sub = new SubSet([1, 2]);
  out.push([...sub].join(",") + "/" + Array.from(sub).join(","));
  const savedSet = Set.prototype[Symbol.iterator];
  Set.prototype[Symbol.iterator] = function* () { yield 7; };
  out.push([...new Set([1, 2])].join(",") + "/" + Array.from(new Set([1, 2])).join(","));
  Set.prototype[Symbol.iterator] = savedSet;
  const setIter = Object.getPrototypeOf(new Set().values());
  const savedNext = setIter.next;
  setIter.next = function () {
    const r = savedNext.call(this);
    if (typeof r.value === "number") r.value *= 10;
    return r;
  };
  out.push([...new Set([2, 3])].join(",") + "/" + Array.from(new Set([2, 3])).join(","));
  setIter.next = savedNext;
  const s = new Set([10, 20, 30]);
  const log = [];
  let err = "";
  try {
    Array.from(s, function (v) {
      log.push("v:" + v);
      setIter.return = function () {
        const next = this.next();
        log.push("ret:" + next.value + ":" + next.done);
        return {};
      };
      throw "boom";
    });
  } catch (e) {
    err = "err:" + e;
  }
  delete setIter.return;
  log.push(err);
  out.push(log.join(","));
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("plain set protocol"),
            "9/9/10|8/8|7/7|20,30/20,30|v:10,ret:20:false,err:boom"
        );
    }

    use crate::eval_fresh;

    fn check(source: &str, expected: &str) {
        let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, expected, "{source}");
    }

    #[test]
    fn array_from_plain_args_and_midloop_mutations() {
        check(
            r#"
        const out1 = [];
        Array.from({ length: 4 }, function (v, k) {
            out1.push(this.tag + ":" + v + ":" + k + ":" + arguments.length);
        }, { tag: "T" });
        const zero = Array.from({ length: 0 }, () => { throw new Error("no"); }).length;
        const nullProto = Object.assign(Object.create(null), { length: 3 });
        const even = Array.from(nullProto, (_, i) => i * 2).join(",");
        const tagged = Array.from({ length: 3, tag: "x" }, (_, i) => i + 1).join(",");
        [out1.join(","), zero, even, tagged].join("|")
        "#,
            "T:undefined:0:2,T:undefined:1:2,T:undefined:2:2,T:undefined:3:2|0|0,2,4|1,2,3",
        );
        check(
            r#"
        const obj = { length: 4 };
        const a = Array.from(obj, function (v, k) {
            if (k === 1) obj[2] = 99;
            return v;
        });
        const obj2 = { length: 3 };
        const b = Array.from(obj2, function (v, k) {
            if (k === 0) Object.defineProperty(Object.prototype, "1", { value: 77, configurable: true });
            return v;
        });
        delete Object.prototype[1];
        const obj3 = { length: 3 };
        const c = Array.from(obj3, function (v, k) {
            if (k === 0) Object.setPrototypeOf(obj3, { 2: 55 });
            return v;
        });
        const show = (list) => list.map((v) => String(v)).join(",");
        [show(a), show(b), show(c)].join("|")
        "#,
            "undefined,undefined,99,undefined|undefined,77,undefined|undefined,undefined,55",
        );
    }

    #[test]
    fn array_from_subclass_species_setter_proxy_getter_and_errors() {
        check(
            r#"
        class Sub extends Array {}
        const sub = Sub.from({ length: 2 }, (_, i) => i + 10);
        const first = [sub instanceof Sub, sub.join(",")].join(":");

        Object.defineProperty(Array, Symbol.species, {
            get() { throw new Error("species"); },
            configurable: true,
        });
        const second = Array.from({ length: 2 }, (_, i) => i).join(",");

        let setterCalls = 0;
        Object.defineProperty(Array.prototype, "0", {
            set() { setterCalls++; },
            configurable: true,
        });
        const made = Array.from({ length: 2 }, (_, i) => i + 5);
        const third = setterCalls + ":" + made.join(",");
        delete Array.prototype[0];

        const log = [];
        const proxy = new Proxy({ length: 2 }, {
            get(target, key) { log.push(String(key)); return target[key]; },
        });
        const fourth = Array.from(proxy, (v, i) => String(v) + i).join(",");

        const getter = {
            get length() { log.push("lenG"); return 2; },
        };
        const fifth = Array.from(getter, (v, i) => i).join(",");
        const sixth = log.join(",");
        delete Array[Symbol.species];

        [first, second, third, fourth, fifth, sixth].join("|")
        "#,
            "true:10,11|0,1|0:5,6|undefined0,undefined1|0,1|Symbol(Symbol.iterator),length,0,1,lenG",
        );
        check(
            r#"
        Object.prototype[Symbol.iterator] = function* () { yield 10; yield 21; };
        let iter;
        try {
            iter = Array.from({ length: 2 }).join(",");
        } finally {
            delete Object.prototype[Symbol.iterator];
        }
        let nonCallable;
        try {
            Array.from({ length: 2 }, 123);
            nonCallable = "no";
        } catch (e) {
            nonCallable = e.name;
        }
        let thrown;
        try {
            Array.from({ length: 3 }, () => { throw new RangeError("stop"); });
            thrown = "no";
        } catch (e) {
            thrown = e.name + ":" + e.message;
        }
        [iter, nonCallable, thrown].join("|")
        "#,
            "10,21|TypeError|RangeError:stop",
        );
    }

    #[test]
    fn array_from_js_iterator_keeps_fresh_values_across_gc() {
        check(
            r#"
        const multi = {
            [Symbol.iterator]() {
                let i = 0;
                return {
                    next() {
                        if (i >= 4) return { value: undefined, done: true };
                        const v = "item:" + i++;
                        return { value: v, done: false };
                    },
                };
            },
        };
        const single = {
            [Symbol.iterator]() {
                let done = false;
                return {
                    next() {
                        if (done) return { value: undefined, done: true };
                        done = true;
                        const n = 1 + 2;
                        return { value: "only:" + n, done: false };
                    },
                };
            },
        };
        const objs = {
            [Symbol.iterator]() {
                let i = 0;
                return {
                    next() {
                        if (i >= 4) return { value: undefined, done: true };
                        const o = { tag: "obj:" + i++ };
                        return { value: o, done: false };
                    },
                };
            },
        };
        [
            Array.from(multi).join(","),
            Array.from(single).join(","),
            Array.from(objs).map((o) => o.tag).join(","),
        ].join("|")
        "#,
            "item:0,item:1,item:2,item:3|only:3|obj:0,obj:1,obj:2,obj:3",
        );
    }

    #[test]
    fn array_from_shortcut_handles_custom_iterators_array_likes_and_errors() {
        check(
            r#"const range = {
            [Symbol.iterator]: () => {
                let i = 0;
                return { next: () => (i < 12 ? { value: i++, done: false } : { done: true }) };
            },
        };
        const direct = Array.from(range).join(","), un = Array.from(range, undefined).join(",");
        const bare = Array.from({ length: 3 });
        const like = bare.length + ":" + (0 in bare && bare[0] === undefined && 2 in bare);
        const withElements = Array.from({ 0: "x", 1: "y", length: 2 }).join(",");
        let nonCallable = "", throwing = "";
        try { Array.from({ [Symbol.iterator]: 123 }); } catch (e) { nonCallable = e.name; }
        const badNext = { [Symbol.iterator]: () => ({ next() { throw new RangeError("stop"); } }) };
        try { Array.from(badNext); } catch (e) { throwing = e.name + ":" + e.message; }
        const generator = { [Symbol.iterator]: () => (function* () { yield "a"; yield "b"; })() };
        const primitives = Array.from(42).length + ":" + Array.from("hi").join(",");
        [direct, un, like, withElements, nonCallable, throwing,
            Array.from(generator).join(","), primitives].join("|")
        "#,
            "0,1,2,3,4,5,6,7,8,9,10,11|0,1,2,3,4,5,6,7,8,9,10,11|\
             3:true|x,y|TypeError|RangeError:stop|a,b|0:h,i",
        );
    }

    #[test]
    fn array_from_mapped_custom_iterable_and_proxy_set() {
        check(
            r#"
        (() => {
            let closed = 0;
            const values = ['a', 'b'];
            const iterable = {
                [Symbol.iterator]() {
                    let i = 0;
                    return {
                        next() {
                            return i < values.length
                                ? { value: values[i++], done: false }
                                : { done: true };
                        },
                        return() { closed++; return { done: true }; },
                    };
                },
            };
            const result = Array.from(
                iterable,
                function (v, i) { return this.p + v + i },
                { p: '#' },
            );
            return result.join(',') + '|' + closed;
        })()
        "#,
            "#a0,#b1|0",
        );
        check(
            r#"
        (() => {
            let closed = 0;
            const err = new Error('mapper');
            const iterable = {
                [Symbol.iterator]() {
                    let i = 0;
                    return {
                        next() {
                            return i < 2
                                ? { value: i++ === 0 ? 'a' : 'b', done: false }
                                : { done: true };
                        },
                        return() { closed++; return { done: true }; },
                    };
                },
            };
            try {
                Array.from(iterable, function (v) { if (v === 'b') throw err; return v });
                return 'no';
            } catch (e) {
                return (e === err) + '|' + closed;
            }
        })()
        "#,
            "true|1",
        );
        check(
            r#"
        (() => {
            let closed = 0, calls = 0;
            const err = new Error('next');
            const iterable = {
                [Symbol.iterator]() {
                    return {
                        next() {
                            calls++;
                            if (calls === 2) throw err;
                            return { value: calls, done: false };
                        },
                        return() { closed++; return { done: true }; },
                    };
                },
            };
            try {
                Array.from(iterable, (v) => v);
                return 'no';
            } catch (e) {
                return (e === err) + '|' + closed;
            }
        })()
        "#,
            "true|0",
        );
        check(
            r#"
        (() => {
            const iterable = {
                [Symbol.iterator]() {
                    return { next() { return 5; } };
                },
            };
            try {
                Array.from(iterable, (v) => v);
                return 'no';
            } catch (e) {
                return e.name;
            }
        })()
        "#,
            "TypeError",
        );
        check(
            r#"
        (() => {
            const proxySet = new Proxy(new Set(['x', 'y']), {
                get(t, k, r) {
                    const value = Reflect.get(t, k, r);
                    return typeof value === 'function' ? value.bind(t) : value;
                },
            });
            return Array.from(proxySet, (x) => '#' + x).join(',');
        })()
        "#,
            "#x,#y",
        );
        check(
            r#"
        (() => {
            let iterReads = 0;
            const obj = {
                get [Symbol.iterator]() { iterReads++; return undefined; },
                length: 2,
                0: 'a',
                1: 'b',
            };
            return Array.from(obj, (x) => x.toUpperCase()).join(',') + '|' + iterReads;
        })()
        "#,
            "A,B|1",
        );
    }
}
