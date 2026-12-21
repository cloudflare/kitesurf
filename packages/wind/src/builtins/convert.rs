// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript object-aware conversions for builtin methods.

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
    name: &str,
    hint: Option<&str>,
) -> Result<Option<Value>, JsError> {
    let atom = vm.atoms.intern(name);
    let method = get_property(vm, host, value, atom)?;
    if !is_callable(vm, method) {
        return Ok(None);
    }
    let args = match hint {
        Some(text) => vec![sval(vm, text)],
        None => Vec::new(),
    };
    let result = vm.call_value(method, value, &args, host)?;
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
    let base = vm.enter_roots();
    vm.root_temp(value);
    let result = to_primitive_object(vm, host, value, hint_string);
    vm.exit_roots(base);
    result
}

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
            return Err(err(ErrorKind::TypeError, "toPrimitive is not a function"));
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
    let order: [&str; 2] = if hint_string {
        ["toString", "valueOf"]
    } else {
        ["valueOf", "toString"]
    };
    for name in order {
        if let Some(result) = call_method(vm, host, value, name, None)?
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

/// Converts any value with ECMAScript `ToString`.
pub(crate) fn to_string_value(vm: &mut Vm, value: Value) -> Result<Value, JsError> {
    to_string_value_with_host(vm, &mut crate::DefaultHost, value)
}

/// Converts any value with ECMAScript `ToString` using `host`.
pub(crate) fn to_string_value_with_host(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    if value.is_string() {
        return Ok(value);
    }
    if let Some(number) = value.as_f64() {
        return Ok(sval(vm, &number_ops::number_to_string(number, 10)));
    }
    if value.is_object() {
        let primitive = to_primitive(vm, host, value, true)?;
        return to_string_value_with_host(vm, host, primitive);
    }
    if value.is_symbol() {
        return Err(err(
            ErrorKind::TypeError,
            "cannot convert a Symbol value to a string",
        ));
    }
    if let Some(id) = value.as_bigint() {
        let text = vm.heap.bigint(id).map(|big| big.to_string());
        let Some(text) = text else {
            return Err(err(ErrorKind::TypeError, "invalid BigInt value"));
        };
        return Ok(sval(vm, &text));
    }
    ops::to_string_value_with_host(vm, host, value)
}

/// Converts any value with ECMAScript `ToNumber`.
pub(crate) fn to_number(vm: &mut Vm, value: Value) -> Result<f64, JsError> {
    to_number_with_host(vm, &mut crate::DefaultHost, value)
}

/// Converts any value with ECMAScript `ToNumber` using `host`.
pub(crate) fn to_number_with_host(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<f64, JsError> {
    if value.is_object() {
        let primitive = to_primitive(vm, host, value, false)?;
        return to_number_with_host(vm, host, primitive);
    }
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Ok(number_ops::string_to_number(&text));
    }
    ops::to_number(vm, host, value)
}

#[cfg(test)]
#[path = "convert_tests.rs"]
mod tests;
