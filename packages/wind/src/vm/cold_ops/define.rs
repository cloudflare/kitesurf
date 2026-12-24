// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instructions that define the properties of object literals and classes.

use super::*;

#[optimize(size)]
pub(super) fn define_data_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
) -> Step {
    let chunk = chunk_or_unhandled(vm)?;
    let value = read_reg(vm, base, args.b1());
    let atom = chunk_atom(vm, chunk, args.atom_hi16())?;
    let Some(id) = read_reg(vm, base, args.b0()).as_object() else {
        return Err(property::type_error("not an object").into());
    };
    let result = if args.arg0 == DEFINE_FUNCTION_NAME {
        upvalue::name_function(vm, id, atom, value)?
    } else {
        let flags = member_flags(vm, id);
        let shape = vm.heap.shape_of(id);
        vm.heap.shapes.prepare_with(shape, atom, flags);
        property::define_data_property(vm, host, id, atom, value, flags)?
    };
    if args.arg0 == DEFINE_FUNCTION_NAME && !result {
        return Err(property::type_error("cannot define name").into());
    }
    Ok(ExtOutcome::Continue)
}

#[optimize(size)]
pub(super) fn define_accessor_prop(vm: &mut Vm, base: usize, args: ExtArgs, getter: bool) -> Step {
    let chunk = chunk_or_unhandled(vm)?;
    let target = read_reg(vm, base, args.b0());
    let accessor = read_reg(vm, base, args.b1());
    let atom = chunk_atom(vm, chunk, args.atom_hi16())?;
    let Some(id) = target.as_object() else {
        return Err(property::type_error("not an object").into());
    };
    let (get, set) = if getter {
        (accessor, Value::UNDEFINED)
    } else {
        (Value::UNDEFINED, accessor)
    };
    property::define_accessor_property(vm, id, atom, get, set)?;
    Ok(ExtOutcome::Continue)
}

#[optimize(size)]
pub(super) fn define_computed_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
) -> Step {
    let target = read_reg(vm, base, args.b0());
    let key = read_reg(vm, base, args.b1());
    let value = read_reg(vm, base, args.b2());
    if args.b3() & crate::compiler::bytecode::DEFINE_OWN != 0 {
        crate::vm::reflect_api::define_member(vm, host, target, key, value, args.b3())?;
        return Ok(ExtOutcome::Continue);
    }
    let Some(id) = target.as_object() else {
        return Err(property::type_error("not an object").into());
    };
    let atom = ops::value_to_atom(vm, host, key)?;
    let result = match args.b3() {
        // A class already has a `prototype` that nothing may replace.
        0 if atom == vm.atom_prototype && vm.heap.kind_of(id) == ObjectKind::Closure => false,
        0 => {
            let flags = member_flags(vm, id);
            property::define_data_property(vm, host, id, atom, value, flags)?
        }
        1 => property::define_accessor_property(vm, id, atom, value, Value::UNDEFINED)?,
        2 => property::define_accessor_property(vm, id, atom, Value::UNDEFINED, value)?,
        3 => property::define_data_property(vm, host, id, atom, value, PropertyFlags::NONE)?,
        _ => {
            let error = JsError::new(ErrorKind::InternalError, "invalid computed property kind");
            return Err(error.into());
        }
    };
    if !result {
        return Err(property::type_error("cannot redefine property").into());
    }
    Ok(ExtOutcome::Continue)
}

#[optimize(size)]
fn member_flags(vm: &Vm, id: crate::value::ObjectId) -> PropertyFlags {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Closure || header.flags & FLAG_IS_PROTO != 0 {
        PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE)
    } else {
        PropertyFlags::DEFAULT
    }
}
