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
    let method = property::get_property(vm, host, value, iterator_atom())?;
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

fn open_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: Value,
    value: Value,
) -> Result<Value, JsError> {
    if returns_receiver(vm, method, value) {
        return Ok(value);
    }
    vm.call_value(method, value, &[], host)
}

pub(super) fn iterator_pair(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<(Value, Value)>, JsError> {
    let Some(method) = iterator_method(vm, host, value)? else {
        return Ok(None);
    };
    let iterator = open_iterator(vm, host, method, value)?;
    if !iterator.is_object() {
        return Err(not_an_object(vm, iterator, CHECK_ITERATOR));
    }
    with_roots(vm, |vm| {
        vm.root_temp(iterator);
        let next = property::get_property(vm, host, iterator, Atom::NEXT)?;
        if !property::is_callable(vm, next) {
            return Err(value_not_a_function(vm, next));
        }
        Ok(Some((iterator, next)))
    })
}

/// Performs `GetIterator` and requires an object iterator with a callable `next`.
pub(crate) fn get_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<(Value, Value), JsError> {
    let method = iterator_method(vm, host, value)?.ok_or_else(|| value_not_iterable(vm, value))?;
    let iterator = open_iterator(vm, host, method, value)?;
    if !iterator.is_object() {
        return Err(not_an_object(vm, iterator, CHECK_ITERATOR));
    }
    with_roots(vm, |vm| {
        vm.root_temp(iterator);
        let next = property::get_property(vm, host, iterator, Atom::NEXT)?;
        if !property::is_callable(vm, next) {
            return Err(value_not_a_function(vm, next));
        }
        Ok((iterator, next))
    })
}

#[rustfmt::skip]
pub(crate) fn protocol_step(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iterator: Value, next: Value) -> Result<(Value, bool), JsError> {
    let step = vm.call_value(next, iterator, &[], host)?;
    if !step.is_object() { return Err(not_an_object(vm, step, CHECK_STEP_RESULT)); }
    with_roots(vm, |vm| {
        vm.root_temp(step);
        let done = property::get_property(vm, host, step, Atom::DONE)?;
        if ops::to_boolean(vm, done) { return Ok((Value::UNDEFINED, true)); }
        Ok((property::get_property(vm, host, step, Atom::VALUE)?, false))
    })
}
