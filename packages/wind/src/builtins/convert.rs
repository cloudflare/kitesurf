// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript object-aware conversions for builtin methods.

use alloc::format;

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::{Vm, get_property, ops};

use super::object::is_callable;
use super::{err, number_ops, sval};

fn call_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    name: Atom,
) -> Result<Option<Value>, JsError> {
    let method = get_property(vm, host, value, name)?;
    if !is_callable(vm, method) {
        return Ok(None);
    }
    let result = vm.call_value(method, value, &[], host)?;
    Ok(Some(result))
}

pub(crate) fn to_primitive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    hint_string: bool,
) -> Result<Value, JsError> {
    if !value.is_object() {
        return Ok(value);
    }
    if let Some(prim) = ops::to_primitive_object_fast(vm, value, !hint_string) {
        return Ok(prim);
    }
    let base = vm.enter_roots();
    vm.root_temp(value);
    let result = to_primitive_object(vm, host, value, hint_string);
    vm.exit_roots(base);
    result
}

#[cold]
#[inline(never)]
fn to_primitive_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    hint_string: bool,
) -> Result<Value, JsError> {
    let symbol_key = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_PRIMITIVE);
    let exotic = get_property(vm, host, value, symbol_key)?;
    if !exotic.is_nullish() {
        if !is_callable(vm, exotic) {
            return Err(not_callable_error(vm, exotic));
        }
        let hint = sval(vm, if hint_string { "string" } else { "number" });
        let result = vm.call_value(exotic, value, &[hint], host)?;
        if !result.is_object() {
            return Ok(result);
        }
        return Err(err(
            ErrorKind::TypeError,
            "Cannot convert object to primitive value",
        ));
    }
    let order = if hint_string {
        [Atom::TO_STRING, Atom::VALUE_OF]
    } else {
        [Atom::VALUE_OF, Atom::TO_STRING]
    };
    for name in order {
        if let Some(result) = call_method(vm, host, value, name)?
            && !result.is_object()
        {
            return Ok(result);
        }
    }
    Err(err(
        ErrorKind::TypeError,
        "Cannot convert object to primitive value",
    ))
}

/// Builds the error for a non-callable `Symbol.toPrimitive` outside the recursion frame.
#[cold]
#[inline(never)]
fn not_callable_error(vm: &Vm, exotic: Value) -> JsError {
    err(
        ErrorKind::TypeError,
        &format!(
            "{} is not a function",
            crate::builtins::describe::call_site_text(vm, exotic)
        ),
    )
}

/// Converts any value with ECMAScript `ToString` using `host`.
pub(crate) fn to_string_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    if let Some(id) = vm.heap.strings.primitive_text(value) {
        return Ok(Value::from_string(id));
    }
    if value.is_object() {
        let primitive = to_primitive(vm, host, value, true)?;
        return to_string_value(vm, host, primitive);
    }
    if value.is_symbol() {
        return Err(err(
            ErrorKind::TypeError,
            "Cannot convert a Symbol value to a string",
        ));
    }
    if let Some(id) = value.as_bigint() {
        let text = crate::builtins::bigint_ops::bigint_to_string(vm, id, 10)?;
        return Ok(sval(vm, &text));
    }
    ops::to_string_value_with_host(vm, host, value)
}

/// Converts any value with ECMAScript `ToNumber` using `host`.
pub(crate) fn to_number(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<f64, JsError> {
    if value.is_object() {
        let primitive = to_primitive(vm, host, value, false)?;
        return to_number(vm, host, primitive);
    }
    if let Some(id) = value.as_string() {
        return string_to_number(vm, id);
    }
    ops::to_number(vm, host, value)
}

/// Converts a string value to a number outside the recursion frame.
#[inline(never)]
fn string_to_number(vm: &mut Vm, id: crate::value::StringId) -> Result<f64, JsError> {
    let strings = &vm.heap.strings;
    strings.try_with_text(id, number_ops::string_to_number)
}

#[cfg(test)]
#[path = "convert_tests.rs"]
mod tests;
