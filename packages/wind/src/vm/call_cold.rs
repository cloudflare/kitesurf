// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold class creation, super-call, Rust-invoked construct, and unwind helpers.

use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CTOR, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, Value};

use super::call::{body_of, caller_top, is_host_callable, pin_chunk, pop_frame_cleanup, restore_regs};
use super::frame::{
    CallFrame, CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_INVOKE, FRAME_IS_STRICT,
    MAX_CALL_DEPTH,
};
use super::Vm;
use super::{property, upvalue};

pub(crate) fn create_class(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    dest_reg: u8,
    child_index: u16,
    heritage_reg: u16,
) -> Result<(), JsError> {
    let frame_index = vm.frames.len().saturating_sub(1);
    let ctor = upvalue::create_closure(vm, frame_index, usize::from(child_index))?;
    let ctor_value = Value::from_object(ctor);
    vm.root_temp(ctor_value);
    let parent = if heritage_reg == 0xFFFF {
        None
    } else {
        vm.regs
            .get(base + usize::from(heritage_reg as u8))
            .and_then(|value| value.as_object())
    };
    let proto_atom = vm.atom_prototype;
    let parent_proto = parent.and_then(|parent_id| {
        property::get_property(vm, host, Value::from_object(parent_id), proto_atom)
            .ok()
            .and_then(|value| value.as_object())
    });
    let mut proto_header = ObjHeader::new(ObjectKind::Ordinary);
    proto_header.shape = ShapeId::EMPTY;
    proto_header.proto = parent_proto.or(vm.intrinsics.object_proto);
    proto_header.flags |= crate::heap::FLAG_IS_PROTO;
    let proto_id = vm.rooted_alloc_object(SlabClass::Class3, proto_header);
    if let Some(parent_id) = parent {
        let mut header = vm.heap.header(ctor);
        header.proto = Some(parent_id);
        vm.heap.set_header(ctor, &header);
    }
    property::define_data_property(
        vm,
        host,
        ctor,
        proto_atom,
        Value::from_object(proto_id),
        crate::shape::PropertyFlags::WRITABLE,
    )?;
    let ctor_atom = vm.atoms.intern("constructor");
    let ctor_flags =
        crate::shape::PropertyFlags::WRITABLE | crate::shape::PropertyFlags::CONFIGURABLE;
    property::define_data_property(vm, host, proto_id, ctor_atom, ctor_value, ctor_flags)?;
    if let Some(slot) = vm.regs.get_mut(base + usize::from(dest_reg)) {
        *slot = ctor_value;
    }
    Ok(())
}

pub(crate) fn super_proto_target(vm: &Vm, recv: Value) -> Option<ObjectId> {
    let id = recv.as_object()?;
    let home = vm.heap.header(id).proto?;
    vm.heap.header(home).proto
}

pub(crate) fn super_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame_closure: ObjectId,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(parent_id) = vm.heap.header(frame_closure).proto else {
        return Err(JsError::new(ErrorKind::TypeError, "no super constructor"));
    };
    let proto_atom = vm.atom_prototype;
    let parent_value = Value::from_object(parent_id);
    let bound_this = vm
        .frames
        .last()
        .and_then(|frame| vm.regs.get(frame.reg_base as usize).copied())
        .filter(|value| value.is_object());
    let instance = match bound_this {
        Some(value) => value,
        None => {
            let proto = property::get_property(vm, host, parent_value, proto_atom)
                .ok()
                .and_then(|value| value.as_object());
            let mut instance_header = ObjHeader::new(ObjectKind::Ordinary);
            instance_header.shape = ShapeId::EMPTY;
            instance_header.proto = proto;
            let id = vm.rooted_alloc_object(SlabClass::Class3, instance_header);
            Value::from_object(id)
        }
    };
    let result = vm.call_value(parent_value, instance, args, host);
    match result {
        Ok(value) if value.is_object() => Ok(value),
        Ok(_) => Ok(instance),
        Err(error) => Err(error),
    }
}

/// Constructs a value from Rust with flattened arguments.
pub(crate) fn construct_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(id) = callee.as_object() else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a constructor",
        ));
    };
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Closure => invoke_closure_construct(vm, host, id, callee, args),
        ObjectKind::NativeFn => construct_native(vm, host, callee, header, args),
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_construct(vm, header.host_handle(), callee, args)
        }
        _ => Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a constructor",
        )),
    }
}

fn construct_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    header: ObjHeader,
    args: &[Value],
) -> Result<Value, JsError> {
    let constructible = header.flags & FLAG_CTOR != 0 && header.flags & FLAG_NON_CONSTRUCTIBLE == 0;
    if !constructible {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a constructor",
        ));
    }
    let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "native function is missing",
        ));
    };
    (native.func)(vm, host, callee, args)
}

fn invoke_closure_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    callee_value: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let header = vm.heap.header(callee);
    let Some(chunk) = vm
        .heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
    else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "closure has no chunk",
        ));
    };
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return Err(JsError::new(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    }
    let (max_regs, strict) = {
        let body = body_of(vm, chunk)?;
        (
            usize::from(body.max_regs).max(1),
            body.flags
                .has(crate::compiler::bytecode::ChunkFlags::STRICT),
        )
    };
    let proto_atom = vm.atom_prototype;
    let proto = property::get_property(vm, host, callee_value, proto_atom)
        .ok()
        .and_then(|value| value.as_object());
    let mut instance_header = ObjHeader::new(ObjectKind::Ordinary);
    instance_header.shape = ShapeId::EMPTY;
    instance_header.proto = proto;
    let instance_id = vm.rooted_alloc_object(SlabClass::Class3, instance_header);
    let instance = Value::from_object(instance_id);
    let base = vm.regs.len();
    vm.regs
        .resize(base + max_regs.max(args.len() + 1), Value::UNDEFINED);
    vm.regs[base] = instance;
    for (index, &arg) in args.iter().enumerate() {
        if base + 1 + index < vm.regs.len() {
            vm.regs[base + 1 + index] = arg;
        }
    }
    let mut flags = FRAME_IS_INVOKE | FRAME_IS_CONSTRUCT | FRAME_HAS_COLD;
    if strict {
        flags |= FRAME_IS_STRICT;
    }
    let cold_idx = vm.cold_frames.len() as u16;
    let mut cold = CallFrameCold::new();
    cold.new_target = callee_value;
    vm.cold_frames.push(cold);
    pin_chunk(vm, chunk);
    vm.frames.push(CallFrame {
        chunk,
        closure: callee,
        pc: 0,
        reg_base: base as u32,
        ret_dst: 0,
        argc: args.len().min(u16::MAX as usize) as u16,
        flags,
        cold_idx,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    vm.run_to_completion(host)
}

/// Pops the top frame after unwinding without delivering a value.
pub(crate) fn pop_frame_for_unwind(vm: &mut Vm) {
    let Some(frame) = vm.frames.last().copied() else {
        return;
    };
    if vm.open_upvals_top >= frame.reg_base {
        upvalue::close_upvalues(vm, frame.reg_base);
    }
    pop_frame_cleanup(vm, frame);
    if let Some(caller) = vm.frames.last().copied() {
        let top = caller_top(vm, caller);
        restore_regs(vm, top);
    } else {
        vm.regs.clear();
    }
}

/// Pops the top frame after a Rust panic caught by the unwind guard.
pub(crate) fn pop_frame_after_panic(vm: &mut Vm) {
    let Some(frame) = vm.frames.last().copied() else {
        return;
    };
    if vm.open_upvals_top >= frame.reg_base {
        upvalue::close_upvalues(vm, frame.reg_base);
    }
    pop_frame_cleanup(vm, frame);
}
