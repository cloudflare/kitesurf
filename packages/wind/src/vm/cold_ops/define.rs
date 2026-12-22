// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instructions that define the properties of object literals and classes.

use super::*;

pub(super) fn define_data_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    instr_pc: u32,
) -> ExtOutcome {
    let Some(chunk) = top_chunk(vm) else {
        return ExtOutcome::Unhandled;
    };
    let value = read_reg(vm, base, args.b1());
    let atom = match chunk_atom(vm, chunk, args.atom_hi16()) {
        Ok(atom) => atom,
        Err(error) => return error_outcome(vm, instr_pc, error),
    };
    let Some(id) = read_reg(vm, base, args.b0()).as_object() else {
        return error_outcome(vm, instr_pc, property::type_error("not an object"));
    };
    let result = if args.arg0 == DEFINE_FUNCTION_NAME {
        upvalue::name_function(vm, id, atom, value)
    } else {
        let flags = member_flags(vm, id);
        let shape = vm.heap.shape_of(id);
        vm.heap.shapes.prepare_with(shape, atom, flags);
        property::define_data_property(vm, host, id, atom, value, flags)
    };
    match result {
        Ok(false) if args.arg0 == DEFINE_FUNCTION_NAME => {
            error_outcome(vm, instr_pc, property::type_error("cannot define name"))
        }
        Ok(_) => ExtOutcome::Continue,
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

pub(super) fn define_accessor_prop(
    vm: &mut Vm,
    base: usize,
    args: ExtArgs,
    getter: bool,
    instr_pc: u32,
) -> ExtOutcome {
    let chunk = match top_chunk(vm) {
        Some(chunk) => chunk,
        None => return ExtOutcome::Unhandled,
    };
    let target = read_reg(vm, base, args.b0());
    let accessor = read_reg(vm, base, args.b1());
    let atom = match chunk_atom(vm, chunk, args.atom_hi16()) {
        Ok(atom) => atom,
        Err(error) => return error_outcome(vm, instr_pc, error),
    };
    let Some(id) = target.as_object() else {
        return error_outcome(
            vm,
            instr_pc,
            JsError::new(ErrorKind::TypeError, "not an object"),
        );
    };
    let (get, set) = if getter {
        (accessor, Value::UNDEFINED)
    } else {
        (Value::UNDEFINED, accessor)
    };
    match property::define_accessor_property(vm, id, atom, get, set) {
        Ok(_) => ExtOutcome::Continue,
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

pub(super) fn define_computed_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    instr_pc: u32,
) -> ExtOutcome {
    let target = read_reg(vm, base, args.b0());
    let key = read_reg(vm, base, args.b1());
    let value = read_reg(vm, base, args.b2());
    if args.b3() & crate::compiler::bytecode::DEFINE_OWN != 0 {
        return match crate::vm::reflect_api::define_member(vm, host, target, key, value, args.b3())
        {
            Ok(()) => ExtOutcome::Continue,
            Err(error) => error_outcome(vm, instr_pc, error),
        };
    }
    let Some(id) = target.as_object() else {
        return error_outcome(
            vm,
            instr_pc,
            JsError::new(ErrorKind::TypeError, "not an object"),
        );
    };
    let atom = match ops::value_to_atom(vm, host, key) {
        Ok(atom) => atom,
        Err(error) => return error_outcome(vm, instr_pc, error),
    };
    let result = match args.b3() {
        // A class already has a `prototype` that nothing may replace.
        0 if atom == vm.atom_prototype && vm.heap.kind_of(id) == ObjectKind::Closure => Ok(false),
        0 => {
            let flags = member_flags(vm, id);
            property::define_data_property(vm, host, id, atom, value, flags)
        }
        1 => property::define_accessor_property(vm, id, atom, value, Value::UNDEFINED),
        2 => property::define_accessor_property(vm, id, atom, Value::UNDEFINED, value),
        3 => property::define_data_property(vm, host, id, atom, value, PropertyFlags::NONE),
        _ => Err(JsError::new(
            ErrorKind::InternalError,
            "invalid computed property kind",
        )),
    };
    match result {
        Ok(false) => error_outcome(
            vm,
            instr_pc,
            property::type_error("cannot redefine property"),
        ),
        Ok(true) => ExtOutcome::Continue,
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

fn member_flags(vm: &Vm, id: crate::value::ObjectId) -> PropertyFlags {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Closure || header.flags & FLAG_IS_PROTO != 0 {
        PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE)
    } else {
        PropertyFlags::DEFAULT
    }
}
