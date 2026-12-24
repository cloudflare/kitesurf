// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Locale-aware Number and BigInt string conversion shared by host and in-crate Intl.

use crate::builtins::{R, arg, with_roots};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

fn intrinsic_number_format_ctor(vm: &mut Vm) -> Option<Value> {
    let atom = vm.atoms.intern("__ks_intl_number_format");
    vm.global_binding(atom).map(|binding| binding.value)
}

/// Formats `value` (Number or BigInt) with the intrinsic `Intl.NumberFormat`.
pub(crate) fn format_with_intl_number_format(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    args: &[Value],
) -> R<Value> {
    if let Some(ctor) = intrinsic_number_format_ctor(vm)
        && ctor
            .as_object()
            .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Host)
    {
        return with_roots(vm, |vm| {
            vm.root_temp(ctor);
            vm.root_temp(value);
            let locales = arg(args, 0);
            let options = arg(args, 1);
            vm.root_temp(locales);
            vm.root_temp(options);
            let formatter = vm.call_value(ctor, Value::UNDEFINED, &[locales, options], host)?;
            vm.root_temp(formatter);
            let atom = vm.atoms.intern("format");
            let format = crate::vm::get_property(vm, host, formatter, atom)?;
            vm.root_temp(format);
            vm.call_value(format, formatter, &[value], host)
        });
    }
    #[cfg(feature = "intl")]
    {
        with_roots(vm, |vm| {
            vm.root_temp(value);
            let locales = arg(args, 0);
            let options = arg(args, 1);
            vm.root_temp(locales);
            vm.root_temp(options);
            crate::builtins::intl::number_format::to_locale_string(
                vm, host, value, locales, options,
            )
        })
    }
    #[cfg(not(feature = "intl"))]
    {
        if let Some(number) = value.as_f64() {
            let text = crate::builtins::number_ops::number_to_string(number, 10);
            return Ok(crate::builtins::sval(vm, &text));
        }
        if let Some(id) = value.as_bigint() {
            let text = vm
                .heap
                .bigint(id)
                .map(|big| big.to_str_radix(10))
                .ok_or_else(|| {
                    crate::builtins::err(crate::error::ErrorKind::TypeError, "invalid BigInt value")
                })?;
            return Ok(crate::builtins::sval(vm, &text));
        }
        crate::builtins::to_str(vm, host, value).map(Value::from_string)
    }
}
