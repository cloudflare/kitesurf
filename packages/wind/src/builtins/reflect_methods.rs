// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The thirteen methods of the global `Reflect` object.

use crate::vm::call_text::not_constructible;
use super::*;

pub(super) fn reflect_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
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
pub(super) fn reflect_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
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
pub(super) fn reflect_define_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.defineProperty")?;
    let atom = key_to_atom(vm, host, arg(args, 1))?;
    with_roots(vm, |vm| {
        vm.root_atom(atom);
        let desc = to_property_descriptor(vm, host, arg(args, 2))?;
        for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
            vm.root_temp(value);
        }
        let result = object_define_own(vm, host, target, atom, &desc)?;
        Ok(bool_value(result))
    })
}
pub(super) fn reflect_delete_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.deleteProperty")?;
    let atom = key_to_atom(vm, host, arg(args, 1))?;
    let result = object_delete(vm, host, target, atom)?;
    Ok(bool_value(result))
}
pub(super) fn reflect_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.get")?;
    let atom = key_to_atom(vm, host, arg(args, 1))?;
    let receiver = if args.len() > 2 { args[2] } else { target };
    object_get(vm, host, target, atom, receiver)
}
pub(super) fn reflect_get_own_property_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.getOwnPropertyDescriptor")?;
    let atom = key_to_atom(vm, host, arg(args, 1))?;
    let Some(desc) = object_get_own_descriptor(vm, host, target, atom)? else {
        return Ok(Value::UNDEFINED);
    };
    from_property_descriptor(vm, host, &desc)
}
pub(super) fn reflect_get_prototype_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.getPrototypeOf")?;
    let proto = object_get_proto(vm, host, target)?;
    Ok(proto.map_or(Value::NULL, Value::from_object))
}
pub(super) fn reflect_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.has")?;
    let atom = key_to_atom(vm, host, arg(args, 1))?;
    let result = object_has(vm, host, target, atom)?;
    Ok(bool_value(result))
}
pub(super) fn reflect_is_extensible(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.isExtensible")?;
    let result = object_is_extensible(vm, host, target)?;
    Ok(bool_value(result))
}
pub(super) fn reflect_own_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.ownKeys")?;
    let keys = object_own_keys(vm, host, target)?;
    make_array_owned(vm, keys)
}
pub(super) fn reflect_prevent_extensions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.preventExtensions")?;
    let result = object_prevent_extensions(vm, host, target)?;
    Ok(bool_value(result))
}
pub(super) fn reflect_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.set")?;
    let atom = key_to_atom(vm, host, arg(args, 1))?;
    let value = arg(args, 2);
    let receiver = if args.len() > 3 { args[3] } else { target };
    let result = object_set(vm, host, target, atom, value, receiver)?;
    Ok(bool_value(result))
}
pub(super) fn reflect_set_prototype_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0), "Reflect.setPrototypeOf")?;
    let proto = arg(args, 1);
    if !proto.is_object() && !proto.is_null() {
        return Err(type_error("prototype must be an object or null"));
    }
    let result = object_set_proto(vm, host, target, proto.as_object())?;
    Ok(bool_value(result))
}
