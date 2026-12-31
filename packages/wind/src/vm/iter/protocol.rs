// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator protocol lookup and next-result validation.

use crate::builtins::with_roots;
use crate::vm::call_text::value_not_a_function;
use crate::vm::known_error::{not_an_object, value_not_iterable};

use super::*;

#[rustfmt::skip]
pub(super) fn iterator_method(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Option<Value>, JsError> {
    let method = if let Some(id) = value.as_object()
        && let Some(found) = crate::vm::plain_object::read_cached(vm, id, iterator_atom())
    {
        found
    } else {
        property::get_property(vm, host, value, iterator_atom())?
    };
    if method.is_nullish() {
        return Ok(None);
    }
    if property::is_callable(vm, method) {
        return Ok(Some(method));
    }
    Err(value_not_iterable(vm, value))
}

/// Whether calling the `[Symbol.iterator]` method of an iterator only gives back the iterator,
/// as it does for generators and other built-in ones.
pub(super) fn returns_receiver(vm: &Vm, method: Value, receiver: Value) -> bool {
    let same = method.is_object() && method.as_object() == vm.intrinsics.iterator_self;
    same && receiver.is_object()
}

fn iterator_pair_from_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: Value,
    value: Value,
) -> Result<(Value, Value), JsError> {
    let iterator = if returns_receiver(vm, method, value) {
        value
    } else {
        vm.call_value(method, value, &[], host)?
    };
    if !iterator.is_object() {
        return Err(not_an_object(vm, iterator, CHECK_ITERATOR));
    }
    with_roots(vm, |vm| {
        vm.root_temp(iterator);
        let next = if let Some(iter_id) = iterator.as_object()
            && let Some(found) = crate::vm::plain_object::read_cached(vm, iter_id, Atom::NEXT)
        {
            found
        } else {
            property::get_property(vm, host, iterator, Atom::NEXT)?
        };
        if !property::is_callable(vm, next) {
            return Err(value_not_a_function(vm, next));
        }
        Ok((iterator, next))
    })
}

/// Performs `GetIterator` and requires an object iterator with a callable `next`.
pub(crate) fn get_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<(Value, Value), JsError> {
    let method = iterator_method(vm, host, value)?.ok_or_else(|| value_not_iterable(vm, value))?;
    iterator_pair_from_method(vm, host, method, value)
}

#[rustfmt::skip]
pub(crate) fn protocol_step(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iterator: Value, next: Value) -> Result<(Value, bool), JsError> {
    let step = vm.call_value(next, iterator, &[], host)?;
    if !step.is_object() { return Err(not_an_object(vm, step, CHECK_STEP_RESULT)); }
    with_roots(vm, |vm| {
        vm.root_temp(step);
        let done = step_property(vm, host, step, Atom::DONE)?;
        if ops::to_boolean(vm, done) { return Ok((Value::UNDEFINED, true)); }
        Ok((step_property(vm, host, step, Atom::VALUE)?, false))
    })
}

/// Reads `done` or `value` of a step result. A plain object that holds the name as a data
/// property answers without the general lookup; getters, proxies and prototypes keep it.
pub(crate) fn step_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    step: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    if let Some(id) = step.as_object()
        && let Some(value) = crate::vm::plain_object::read_cached(vm, id, atom)
    {
        return Ok(value);
    }
    property::get_property(vm, host, step, atom)
}

/// Closes `iterator` on normal completion when `done` is still `false`.
/// Mirrors `emit_iterator_return_call`, checking that any return result is an object.
fn close_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
) -> Result<(), JsError> {
    with_roots(vm, |vm| {
        vm.root_temp(iterator);
        let method = property::get_property(vm, host, iterator, Atom::RETURN)?;
        if method.is_nullish() {
            return Ok(());
        }
        if !property::is_callable(vm, method) {
            return Err(value_not_a_function(vm, method));
        }
        let result = vm.call_value(method, iterator, &[], host)?;
        if !result.is_object() {
            return Err(not_an_object(vm, result, CHECK_STEP_RESULT));
        }
        Ok(())
    })
}

/// Slow path for self-contained `ExtOp::UnpackArray` (jump delta 0) on holes,
/// sparse arrays, custom iterables, primitives, or mutated array prototypes.
#[inline(never)]
#[optimize(size)]
pub(in crate::vm) fn unpack_array_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    arg0: u16,
    payload: u32,
) -> Result<(), JsError> {
    if crate::vm::sign_extend_24(payload) != 0 {
        return Ok(());
    }
    let source = vm
        .regs
        .get(base + usize::from(arg0 as u8))
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let dst = usize::from(arg0 >> 8);
    let count = (payload >> 24) as usize;
    with_roots(vm, |vm| {
        vm.root_temp(source);
        let (iterator, next) = get_iterator(vm, host, source)?;
        vm.root_temp(iterator);
        vm.root_temp(next);
        let mut done = false;
        for i in 0..count {
            let value = if done {
                Value::UNDEFINED
            } else {
                let (val, is_done) = protocol_step(vm, host, iterator, next)?;
                done = is_done;
                val
            };
            if let Some(slot) = vm.regs.get_mut(base + dst + i) {
                *slot = value;
            }
        }
        if !done {
            close_iterator(vm, host, iterator)?;
        }
        Ok(())
    })
}
