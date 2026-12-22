// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Array.prototype.toString` and `toLocaleString` formatting helpers.

use super::join::COMMA;
use super::ops;
use crate::builtins::sval;
use crate::string::TextBuilder;
use super::*;

pub(super) fn array_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let join_atom = vm.atoms.intern("join");
    let join_method = get_property(vm, host, this, join_atom)?;
    if is_callable(vm, join_method) {
        return vm.call_value(join_method, this, &[], host);
    }
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = get_property(vm, host, this, tag_atom)?;
    if let Some(id) = tag.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Ok(sval(vm, &format!("[object {text}]")));
    }
    let Some(object_id) = this.as_object() else {
        return Ok(sval(vm, "[object Object]"));
    };
    let header = vm.heap.header(object_id);
    let builtin = if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
        if is_array_value(vm, host, this)? {
            "Array"
        } else if is_callable(vm, this) {
            "Function"
        } else {
            "Object"
        }
    } else {
        match header.kind {
            ObjectKind::Array => "Array",
            ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => "Function",
            ObjectKind::Date => "Date",
            ObjectKind::RegExp => "RegExp",
            ObjectKind::Ordinary => {
                let proto = header.proto;
                if proto == vm.intrinsics.boolean_proto {
                    "Boolean"
                } else if proto == vm.intrinsics.number_proto {
                    "Number"
                } else if proto == vm.intrinsics.string_proto {
                    "String"
                } else if proto == vm.intrinsics.bigint_proto {
                    "BigInt"
                } else if proto == vm.intrinsics.error_proto
                    || proto == vm.intrinsics.type_error_proto
                    || proto == vm.intrinsics.range_error_proto
                    || proto == vm.intrinsics.reference_error_proto
                    || proto == vm.intrinsics.syntax_error_proto
                    || proto == vm.intrinsics.eval_error_proto
                    || proto == vm.intrinsics.uri_error_proto
                {
                    "Error"
                } else {
                    "Object"
                }
            }
            _ => "Object",
        }
    };
    Ok(sval(vm, &format!("[object {builtin}]")))
}

pub(super) fn array_to_locale_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let locales = arg(args, 0);
    let options = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(locales);
        vm.root_temp(options);
        let len = length_of(vm, host, this)?;
        let locale_atom = vm.atoms.intern("toLocaleString");
        let mut out = TextBuilder::default();
        for index in 0..len {
            if index > 0 {
                out.push_text(COMMA);
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            if value.is_nullish() {
                continue;
            }
            let method = get_property(vm, host, value, locale_atom)?;
            if is_callable(vm, method) {
                let result = vm.call_value(method, value, &[locales, options], host)?;
                vm.root_temp(result);
                let text = ops::to_string_id_value(vm, host, result)?;
                out.push_string(&vm.heap.strings, text);
                continue;
            }
            let mut active = ops::Active::new();
            ops::append_join_element(vm, host, value, &mut out, &mut active)?;
        }
        Ok(Value::from_string(out.finish(&mut vm.heap.strings)))
    })
}
