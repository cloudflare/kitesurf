// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared installation and conversion helpers for plain Temporal types.

use crate::builtins::{R, arg, err, sval};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::{NativeFnPtr, Vm};

use super::convert::finite_f64;
use super::{add_constructor, add_getter, add_method_len};

/// Generates a prototype getter that reads a temporal receiver.
macro_rules! getter {
    ($name:ident, $read:path, |$vm:ident, $value:ident| $body:block) => {
        fn $name($vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
            let $value = $read($vm, this)?;
            $body
        }
    };
}
pub(crate) use getter;

/// Converts a constructor argument with `ToIntegerWithTruncation`.
pub(crate) fn integer_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> R<f64> {
    let value = arg(args, index);
    Ok(finite_f64(vm, host, value)?.trunc())
}

/// Converts a constructor argument to an `i32`, rejecting out-of-range values.
#[optimize(size)]
pub(crate) fn i32_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> R<i32> {
    let value = integer_arg(vm, host, args, index)?;
    if value < f64::from(i32::MIN) || value > f64::from(i32::MAX) {
        return Err(err(ErrorKind::RangeError, "integer argument out of range"));
    }
    Ok(value as i32)
}

/// Converts a constructor argument to a `u8`, rejecting negatives.
#[optimize(size)]
pub(crate) fn u8_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> R<u8> {
    let value = integer_arg(vm, host, args, index)?;
    if !(0.0..=255.0).contains(&value) {
        return Err(err(ErrorKind::RangeError, "integer argument out of range"));
    }
    Ok(value as u8)
}

/// Converts a constructor argument to a `u16`, rejecting negatives.
#[optimize(size)]
pub(crate) fn u16_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> R<u16> {
    let value = integer_arg(vm, host, args, index)?;
    if !(0.0..=65535.0).contains(&value) {
        return Err(err(ErrorKind::RangeError, "integer argument out of range"));
    }
    Ok(value as u16)
}

/// Returns a boolean JS value.
pub(crate) fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

/// Returns a string JS value.
pub(crate) fn text_value(vm: &mut Vm, text: &str) -> Value {
    sval(vm, text)
}

#[optimize(size)]
fn to_primitive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let hint = crate::builtins::to_text(vm, host, arg(args, 0))?;
    let method = match hint.as_str() {
        "string" | "default" => "toString",
        "number" => "valueOf",
        _ => return Err(err(ErrorKind::TypeError, "invalid primitive hint")),
    };
    let atom = vm.atoms.intern(method);
    let function = crate::vm::get_property(vm, host, this, atom)?;
    if !crate::builtins::object::is_callable(vm, function) {
        return Err(err(ErrorKind::TypeError, "method is not callable"));
    }
    vm.call_value(function, this, &[], host)
}

#[optimize(size)]
fn add_proto_metadata(vm: &mut Vm, proto: ObjectId, name: &str) {
    let base = vm.enter_roots();
    let tag_atom = crate::atom::Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag_text = format!("Temporal.{name}");
    let tag_value = sval(vm, &tag_text);
    vm.root_temp(tag_value);
    let _ = crate::builtins::object::define_data(
        vm,
        proto,
        tag_atom,
        tag_value,
        crate::shape::PropertyFlags::CONFIGURABLE,
    );
    if vm.proposals {
        let primitive_atom =
            crate::atom::Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_PRIMITIVE);
        let native = vm.register_native(primitive_atom, to_primitive);
        crate::builtins::object::set_function_meta(vm, native, "[Symbol.toPrimitive]", 1);
        super::mark_non_ctor(vm, native);
        vm.root_temp(native);
        let _ = crate::builtins::object::define_data(
            vm,
            proto,
            primitive_atom,
            native,
            super::METHOD_FLAGS,
        );
    }
    vm.exit_roots(base);
}

/// Installs a type's constructor, prototype methods, and accessors.
#[inline(never)]
#[optimize(size)]
pub(crate) fn install_type(
    vm: &mut Vm,
    temporal: ObjectId,
    spec: (&str, NativeFnPtr, u32),
    statics: &[(&str, NativeFnPtr, u32)],
    methods: &[(&str, NativeFnPtr, u32)],
    getters: &[(&str, NativeFnPtr)],
) {
    let Ok((proto, ctor_id)) = add_constructor(vm, temporal, spec.0, spec.1, spec.2) else {
        return;
    };
    for &(method_name, func, len) in statics {
        add_method_len(vm, ctor_id, method_name, func, len);
    }
    for &(method_name, func, len) in methods {
        add_method_len(vm, proto, method_name, func, len);
    }
    for &(getter_name, func) in getters {
        add_getter(vm, proto, getter_name, func);
    }
    add_proto_metadata(vm, proto, spec.0);
}

/// Installs all five plain Temporal types.
#[inline(never)]
#[optimize(size)]
pub(crate) fn install_plain_temporal(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    super::plain_date::install(vm, temporal);
    super::plain_time::install(vm, temporal);
    super::plain_date_time::install(vm, temporal);
    super::plain_year_month::install(vm, temporal);
    super::plain_month_day::install(vm, temporal);
    vm.exit_roots(base);
}

/// Common `valueOf` implementation for all Temporal types.
#[optimize(size)]
pub(crate) fn value_of(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    Err(err(
        ErrorKind::TypeError,
        "Cannot convert a Temporal object to a primitive value",
    ))
}
