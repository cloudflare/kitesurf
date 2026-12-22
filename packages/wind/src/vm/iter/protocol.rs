// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator protocol lookup and next-result validation.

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
    Err(type_error("@@iterator is not callable"))
}

pub(super) fn iterator_pair(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<(Value, Value)>, JsError> {
    let Some(method) = iterator_method(vm, host, value)? else {
        return Ok(None);
    };
    let iterator = vm.call_value(method, value, &[], host)?;
    if !iterator.is_object() {
        return Err(type_error("iterator is not an object"));
    }
    let next_atom = vm.atoms.intern("next");
    let next = property::get_property(vm, host, iterator, next_atom)?;
    if !property::is_callable(vm, next) {
        return Err(type_error("iterator next is not a function"));
    }
    Ok(Some((iterator, next)))
}

/// Performs `GetIterator` and requires an object iterator with a callable `next`.
pub(crate) fn get_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<(Value, Value), JsError> {
    let method =
        iterator_method(vm, host, value)?.ok_or_else(|| type_error("value is not iterable"))?;
    let iterator = vm.call_value(method, value, &[], host)?;
    if !iterator.is_object() {
        return Err(type_error("iterator is not an object"));
    }
    let next_atom = vm.atoms.intern("next");
    let next = property::get_property(vm, host, iterator, next_atom)?;
    if !property::is_callable(vm, next) {
        return Err(type_error("iterator next is not a function"));
    }
    Ok((iterator, next))
}

#[rustfmt::skip]
pub(crate) fn protocol_step(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iterator: Value, next: Value) -> Result<(Value, bool), JsError> {
    let step = vm.call_value(next, iterator, &[], host)?;
    if !step.is_object() { return Err(type_error("iterator result is not an object")); }
    let done_atom = vm.atoms.intern("done");
    let done = property::get_property(vm, host, step, done_atom)?;
    if ops::to_boolean(vm, done) { return Ok((Value::UNDEFINED, true)); }
    let value_atom = vm.atoms.intern("value");
    Ok((property::get_property(vm, host, step, value_atom)?, false))
}
