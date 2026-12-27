// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The thirteen methods of the global `Reflect` object.

use crate::vm::call_text::not_constructible;
use super::*;

#[optimize(size)]
fn apply_body(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    if !is_callable_value(vm, target) {
        return Err(type_error(&super::super::function::non_callable_message(
            vm, "apply", target,
        )));
    }
    let this_arg = arg(args, 1);
    let values = create_list_from_array_like(vm, host, arg(args, 2), false)?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(this_arg);
        for &value in &values {
            vm.root_temp(value);
        }
        call_function(vm, host, target, this_arg, &values)
    })
}

#[optimize(size)]
fn construct_body(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    if !is_constructor_value(vm, target) {
        return Err(not_constructible(vm, target));
    }
    let values = create_list_from_array_like(vm, host, arg(args, 1), false)?;
    let new_target = if args.len() > 2 { args[2] } else { target };
    if !is_constructor_value(vm, new_target) {
        return Err(not_constructible(vm, new_target));
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(new_target);
        for &value in &values {
            vm.root_temp(value);
        }
        construct_function(vm, host, target, &values, new_target)
    })
}

#[optimize(size)]
pub(super) fn reflect_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    match magic {
        1 => apply_body(vm, host, args),
        2 => construct_body(vm, host, args),
        3 => {
            let (target, atom) = keyed_target(vm, host, args, "Reflect.defineProperty")?;
            with_roots(vm, |vm| {
                vm.root_temp(target);
                vm.root_atom(atom);
                let desc = to_property_descriptor(vm, host, arg(args, 2))?;
                for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
                    vm.root_temp(value);
                }
                let result = object_define_own(vm, host, target, atom, &desc)?;
                Ok(bool_value(result))
            })
        }
        4 => {
            let (target, atom) = keyed_target(vm, host, args, "Reflect.deleteProperty")?;
            Ok(bool_value(object_delete(vm, host, target, atom)?))
        }
        5 => {
            let (target, atom) = keyed_target(vm, host, args, "Reflect.get")?;
            let receiver = if args.len() > 2 { args[2] } else { target };
            object_get(vm, host, target, atom, receiver)
        }
        6 => {
            let (target, atom) = keyed_target(vm, host, args, "Reflect.getOwnPropertyDescriptor")?;
            let Some(desc) = object_get_own_descriptor(vm, host, target, atom)? else {
                return Ok(Value::UNDEFINED);
            };
            from_property_descriptor(vm, host, &desc)
        }
        7 => {
            let target = require_object(arg(args, 0), "Reflect.getPrototypeOf")?;
            let proto = object_get_proto(vm, host, target)?;
            Ok(proto.map_or(Value::NULL, Value::from_object))
        }
        8 => {
            let (target, atom) = keyed_target(vm, host, args, "Reflect.has")?;
            Ok(bool_value(object_has(vm, host, target, atom)?))
        }
        9 => {
            let target = require_object(arg(args, 0), "Reflect.isExtensible")?;
            Ok(bool_value(object_is_extensible(vm, host, target)?))
        }
        10 => {
            let target = require_object(arg(args, 0), "Reflect.ownKeys")?;
            let keys = object_own_keys(vm, host, target)?;
            make_array_owned(vm, keys)
        }
        11 => {
            let target = require_object(arg(args, 0), "Reflect.preventExtensions")?;
            Ok(bool_value(object_prevent_extensions(vm, host, target)?))
        }
        12 => {
            let (target, atom) = keyed_target(vm, host, args, "Reflect.set")?;
            let value = arg(args, 2);
            let receiver = if args.len() > 3 { args[3] } else { target };
            Ok(bool_value(object_set(
                vm, host, target, atom, value, receiver,
            )?))
        }
        13 => {
            let target = require_object(arg(args, 0), "Reflect.setPrototypeOf")?;
            let proto = arg(args, 1);
            if !proto.is_object() && !proto.is_null() {
                return Err(type_error("prototype must be an object or null"));
            }
            let result = object_set_proto(vm, host, target, proto.as_object())?;
            Ok(bool_value(result))
        }
        _ => Err(type_error("invalid Reflect method tag")),
    }
}

pub(super) fn reflect_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    reflect_method(vm, host, this, args, 2)
}
