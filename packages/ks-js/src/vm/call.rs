// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! In-loop JS call/construct dispatch, native and host calls, and frame teardown.

use smallvec::SmallVec;

use crate::compiler::bytecode::{ChunkBody, ChunkFlags};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::frame::{
    CallFrame, CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY, FRAME_IS_INVOKE,
    FRAME_IS_STRICT, MAX_CALL_DEPTH, PendingCompletion,
};
use super::upvalue;
use super::{CallOutcome, OpResult, ReturnOutcome, Vm};
use super::{exception, ic, property};

fn body_of(vm: &Vm, chunk: ChunkId) -> Result<&ChunkBody, JsError> {
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))
}

fn pin_chunk(vm: &mut Vm, chunk: ChunkId) {
    if let Some(entry) = vm.chunks.get_mut(chunk) {
        entry.active_frames = entry.active_frames.saturating_add(1);
    }
}

fn unpin_chunk(vm: &mut Vm, chunk: ChunkId) {
    if let Some(entry) = vm.chunks.get_mut(chunk) {
        entry.active_frames = entry.active_frames.saturating_sub(1);
    }
}

fn ensure_regs(vm: &mut Vm, length: usize) {
    if vm.regs.len() < length {
        vm.regs.resize(length, Value::UNDEFINED);
    }
}

/// Grows the register window and clears callee temporaries to `undefined`.
#[inline]
fn reserve_frame_regs(vm: &mut Vm, new_base: usize, max_regs: usize, first_free: usize) {
    let end = new_base + max_regs;
    let old_len = vm.regs.len();
    if end > old_len {
        vm.regs.resize(end, Value::UNDEFINED);
    }
    if first_free < end && first_free < old_len {
        vm.regs[first_free..end.min(old_len)].fill(Value::UNDEFINED);
    }
}

fn restore_regs(vm: &mut Vm, top: usize) {
    if vm.regs.len() < top {
        vm.regs.resize(top, Value::UNDEFINED);
    } else {
        vm.regs.truncate(top);
    }
}

/// Pushes a plain JS closure frame when the callee needs no cold state.
#[inline]
pub(crate) fn push_closure_fast(
    vm: &mut Vm,
    callee: ObjectId,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> Option<(ChunkId, usize)> {
    if vm.frames.is_empty() || vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let (kind, payload) = vm.heap.kind_payload_of(callee);
    if kind != ObjectKind::Closure {
        return None;
    }
    let chunk = vm
        .heap
        .closures
        .get_raw(payload)
        .and_then(|data| data.chunk)?;
    let (max_regs, strict) = {
        let body = vm.chunks.get(chunk).and_then(|entry| entry.as_resident())?;
        (
            usize::from(body.max_regs).max(1),
            body.flags.has(ChunkFlags::STRICT),
        )
    };
    let new_base = caller_base + usize::from(a) + 1;
    let first_free = new_base + 1 + usize::from(argc);
    reserve_frame_regs(vm, new_base, max_regs, first_free);
    pin_chunk(vm, chunk);
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = resume_pc;
    }
    let mut flags = 0u16;
    if strict {
        flags |= FRAME_IS_STRICT;
    }
    vm.frames.push(CallFrame {
        chunk,
        closure: callee,
        pc: 0,
        reg_base: new_base as u32,
        ret_dst: u16::from(a),
        argc: u16::from(argc),
        flags,
        cold_idx: u16::MAX,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    Some((chunk, new_base))
}

fn fast_prototype(vm: &Vm, callee: ObjectId, atom: crate::atom::Atom) -> Option<Option<ObjectId>> {
    let header = vm.heap.header(callee);
    if header.shape == ShapeId::PROXY {
        return None;
    }
    if header.shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw(header.aux)?;
        let entry = dict.get(atom)?;
        if entry.flags.is_accessor() {
            return None;
        }
        return Some(entry.value.as_object());
    }
    let slot = vm.heap.shapes.lookup(header.shape, atom)?;
    if slot.flags.is_accessor() {
        return None;
    }
    let value = property::read_own_slot(vm, callee, header, slot.offset);
    Some(value.as_object())
}

/// Pushes a constructor frame with a fast prototype lookup and allocation.
#[inline]
pub(crate) fn push_construct_fast(
    vm: &mut Vm,
    callee: ObjectId,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> Option<(ChunkId, usize)> {
    if vm.frames.is_empty() || vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let (kind, payload) = vm.heap.kind_payload_of(callee);
    if kind != ObjectKind::Closure {
        return None;
    }
    let chunk = vm
        .heap
        .closures
        .get_raw(payload)
        .and_then(|data| data.chunk)?;
    let (max_regs, strict) = {
        let body = vm.chunks.get(chunk).and_then(|entry| entry.as_resident())?;
        (
            usize::from(body.max_regs).max(1),
            body.flags.has(ChunkFlags::STRICT),
        )
    };
    let proto = fast_prototype(vm, callee, vm.atom_prototype)?;
    let new_base = caller_base + usize::from(a);
    let first_free = new_base + 1 + usize::from(argc);
    reserve_frame_regs(vm, new_base, max_regs, first_free);
    let mut instance_header = ObjHeader::new(ObjectKind::Ordinary);
    instance_header.shape = ShapeId::EMPTY;
    instance_header.proto = proto;
    let instance_id = vm.rooted_alloc_object(SlabClass::Class3, instance_header);
    vm.regs[new_base] = Value::from_object(instance_id);
    let cold_idx = vm.cold_frames.len() as u16;
    let mut cold = CallFrameCold::new();
    cold.new_target = Value::from_object(callee);
    vm.cold_frames.push(cold);
    pin_chunk(vm, chunk);
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = resume_pc;
    }
    let mut flags = FRAME_IS_CONSTRUCT | FRAME_HAS_COLD;
    if strict {
        flags |= FRAME_IS_STRICT;
    }
    vm.frames.push(CallFrame {
        chunk,
        closure: callee,
        pc: 0,
        reg_base: new_base as u32,
        ret_dst: u16::from(a),
        argc: u16::from(argc),
        flags,
        cold_idx,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    Some((chunk, new_base))
}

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

#[inline]
pub(crate) fn caller_top(vm: &Vm, frame: CallFrame) -> usize {
    let max_regs = body_of(vm, frame.chunk).map_or(1, |body| usize::from(body.max_regs));
    (frame.reg_base as usize).saturating_add(max_regs)
}

pub(crate) fn ensure_cold_frame_for_init(vm: &mut Vm) -> u16 {
    let frame_index = vm.frames.len().saturating_sub(1);
    let frame = vm.frames[frame_index];
    if frame.has_flag(FRAME_HAS_COLD) {
        return frame.cold_idx;
    }
    let index = vm.cold_frames.len() as u16;
    vm.cold_frames.push(CallFrameCold::new());
    let frame = &mut vm.frames[frame_index];
    frame.flags |= FRAME_HAS_COLD;
    frame.cold_idx = index;
    index
}

pub(crate) fn pop_frame_cleanup(vm: &mut Vm, frame: CallFrame) {
    unpin_chunk(vm, frame.chunk);
    exception::pop_cold_frame(
        vm,
        vm.frames.len().saturating_sub(1),
        frame.has_cold(),
        frame.cold_idx,
    );
    vm.frames.pop();
    vm.active_frames = vm.active_frames.saturating_sub(1);
}

pub(crate) fn push_entry_frame(
    vm: &mut Vm,
    chunk: ChunkId,
    this: Value,
    args: &[Value],
) -> Result<(), JsError> {
    if !vm.frames.is_empty() {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "VM already has active frames",
        ));
    }
    let (max_regs, param_count, strict) = {
        let body = body_of(vm, chunk)?;
        (
            usize::from(body.max_regs).max(1),
            usize::from(body.param_count),
            body.flags
                .has(crate::compiler::bytecode::ChunkFlags::STRICT),
        )
    };
    let closure = super::make_closure_value(vm, chunk);
    vm.regs.clear();
    ensure_regs(vm, max_regs);
    vm.regs[0] = this;
    for (index, &arg) in args.iter().enumerate() {
        let slot = index + 1;
        if slot < vm.regs.len() {
            vm.regs[slot] = arg;
        }
    }
    let required = 1 + param_count;
    for slot in (args.len() + 1)..required.min(vm.regs.len()) {
        vm.regs[slot] = Value::UNDEFINED;
    }
    let mut flags = FRAME_IS_ENTRY;
    if strict {
        flags |= FRAME_IS_STRICT;
    }
    pin_chunk(vm, chunk);
    vm.frames.push(CallFrame {
        chunk,
        closure,
        pc: 0,
        reg_base: 0,
        ret_dst: 0,
        argc: args.len().min(u16::MAX as usize) as u16,
        flags,
        cold_idx: u16::MAX,
    });
    vm.active_frames = 1;
    Ok(())
}

fn is_host_callable(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Host && header.flags & FLAG_CALLABLE != 0
}

#[derive(Clone, Copy)]
struct CallSite {
    caller_base: usize,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
}

fn push_js_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    site: CallSite,
    construct: bool,
) -> CallOutcome {
    let CallSite {
        caller_base,
        a,
        argc,
        instr_pc,
        resume_pc,
    } = site;
    let header = vm.heap.header(callee);
    if header.kind != ObjectKind::Closure {
        return CallOutcome::Unhandled;
    }
    let closure_index = header.payload as u32;
    let Some(chunk) = vm
        .heap
        .closures
        .get_raw(closure_index)
        .and_then(|data| data.chunk)
    else {
        let error = JsError::new(ErrorKind::InternalError, "closure has no chunk");
        return fail_call(vm, instr_pc, error);
    };
    if vm.frames.len() >= MAX_CALL_DEPTH {
        let error = JsError::new(ErrorKind::RangeError, "Maximum call stack size exceeded");
        return fail_call(vm, instr_pc, error);
    }
    let (max_regs, param_count, strict) = match body_of(vm, chunk) {
        Ok(body) => (
            usize::from(body.max_regs).max(1),
            usize::from(body.param_count),
            body.flags
                .has(crate::compiler::bytecode::ChunkFlags::STRICT),
        ),
        Err(error) => return fail_call(vm, instr_pc, error),
    };
    let Some(caller_frame) = vm.frames.last_mut() else {
        let error = JsError::new(ErrorKind::InternalError, "no caller frame");
        return fail_call(vm, instr_pc, error);
    };
    caller_frame.pc = resume_pc;
    let new_base = if construct {
        caller_base + usize::from(a)
    } else {
        caller_base + usize::from(a) + 1
    };
    ensure_regs(vm, new_base + max_regs);
    let mut cold_idx = u16::MAX;
    let mut flags = 0u16;
    if strict {
        flags |= FRAME_IS_STRICT;
    }
    if construct {
        flags |= FRAME_IS_CONSTRUCT;
        let proto_atom = vm.atom_prototype;
        let proto = property::get_property(vm, host, Value::from_object(callee), proto_atom)
            .ok()
            .and_then(|value| value.as_object());
        let mut instance_header = ObjHeader::new(ObjectKind::Ordinary);
        instance_header.shape = ShapeId::EMPTY;
        instance_header.proto = proto;
        let instance_id = vm.rooted_alloc_object(SlabClass::Class3, instance_header);
        let instance = Value::from_object(instance_id);
        vm.regs[new_base] = instance;
        cold_idx = vm.cold_frames.len() as u16;
        let mut cold = CallFrameCold::new();
        cold.new_target = Value::from_object(callee);
        vm.cold_frames.push(cold);
        flags |= FRAME_HAS_COLD;
    }
    let first_free = new_base + 1 + usize::from(argc);
    let end = new_base + max_regs;
    if first_free < end {
        vm.regs[first_free..end].fill(Value::UNDEFINED);
    }
    let _ = param_count;
    pin_chunk(vm, chunk);
    vm.frames.push(CallFrame {
        chunk,
        closure: callee,
        pc: 0,
        reg_base: new_base as u32,
        ret_dst: u16::from(a),
        argc: u16::from(argc),
        flags,
        cold_idx,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    CallOutcome::Pushed
}

fn fail_call(vm: &mut Vm, instr_pc: u32, error: JsError) -> CallOutcome {
    match exception::raise_error(vm, instr_pc, error) {
        OpResult::Caught => CallOutcome::Caught,
        _ => CallOutcome::Unhandled,
    }
}

fn read_call_args(vm: &Vm, caller_base: usize, a: u8, argc: u8) -> SmallVec<[Value; 8]> {
    let start = caller_base + usize::from(a) + 2;
    let end = (start + usize::from(argc)).min(vm.regs.len());
    let mut args = SmallVec::new();
    if let Some(slice) = vm.regs.get(start..end) {
        args.extend_from_slice(slice);
    }
    args
}

fn dispatch_window_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site: CallSite,
) -> CallOutcome {
    let CallSite {
        caller_base,
        a,
        argc,
        instr_pc,
        resume_pc,
    } = site;
    let _ = resume_pc;
    let Some(callee_id) = callee.as_object() else {
        let error = JsError::new(ErrorKind::TypeError, "value is not a function");
        return fail_call(vm, instr_pc, error);
    };
    let header = vm.heap.header(callee_id);
    if header.kind == ObjectKind::Closure {
        return push_js_frame(vm, host, callee_id, site, false);
    }
    let this = vm
        .regs
        .get(caller_base + usize::from(a) + 1)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let args = read_call_args(vm, caller_base, a, argc);
    let result = match header.kind {
        ObjectKind::NativeFn => {
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
                let error = JsError::new(ErrorKind::InternalError, "native function is missing");
                return fail_call(vm, instr_pc, error);
            };
            (native.func)(vm, host, this, &args)
        }
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_call(vm, header.host_handle(), this, &args)
        }
        _ => Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a function",
        )),
    };
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            return match exception::raise_error(vm, instr_pc, error) {
                OpResult::Caught => CallOutcome::Caught,
                _ => CallOutcome::Unhandled,
            };
        }
    };
    let dest = caller_base + usize::from(a);
    if dest < vm.regs.len() {
        vm.regs[dest] = value;
    }
    CallOutcome::Value(value)
}

/// Dispatches a known callee value through the caller's overlapping window.
pub(crate) fn call_known(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> CallOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return CallOutcome::Unhandled;
    };
    let site = CallSite {
        caller_base: frame.reg_base as usize,
        a,
        argc,
        instr_pc,
        resume_pc,
    };
    dispatch_window_call(vm, host, callee, site)
}

/// Executes `Call` against the caller's overlapping window.
pub(crate) fn call_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> CallOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return CallOutcome::Unhandled;
    };
    let caller_base = frame.reg_base as usize;
    let callee_slot = caller_base + usize::from(a);
    let callee = vm
        .regs
        .get(callee_slot)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let site = CallSite {
        caller_base,
        a,
        argc,
        instr_pc,
        resume_pc,
    };
    dispatch_window_call(vm, host, callee, site)
}

/// Executes `Construct` with `[callee, args..]` in the caller's window.
pub(crate) fn construct_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> CallOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return CallOutcome::Unhandled;
    };
    let caller_base = frame.reg_base as usize;
    let callee_slot = caller_base + usize::from(a);
    let callee = vm
        .regs
        .get(callee_slot)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let Some(callee_id) = callee.as_object() else {
        let error = JsError::new(ErrorKind::TypeError, "value is not a constructor");
        return fail_call(vm, instr_pc, error);
    };
    let header = vm.heap.header(callee_id);
    if header.kind == ObjectKind::Closure {
        let site = CallSite {
            caller_base,
            a,
            argc,
            instr_pc,
            resume_pc,
        };
        return push_js_frame(vm, host, callee_id, site, true);
    }
    let start = caller_base + usize::from(a) + 1;
    let end = (start + usize::from(argc)).min(vm.regs.len());
    let mut args: SmallVec<[Value; 8]> = SmallVec::new();
    if let Some(slice) = vm.regs.get(start..end) {
        args.extend_from_slice(slice);
    }
    let result = match header.kind {
        ObjectKind::NativeFn => {
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
                let error = JsError::new(ErrorKind::InternalError, "native function is missing");
                return fail_call(vm, instr_pc, error);
            };
            (native.func)(vm, host, callee, &args)
        }
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_construct(vm, header.host_handle(), callee, &args)
        }
        _ => Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a constructor",
        )),
    };
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            return match exception::raise_error(vm, instr_pc, error) {
                OpResult::Caught => CallOutcome::Caught,
                _ => CallOutcome::Unhandled,
            };
        }
    };
    if callee_slot < vm.regs.len() {
        vm.regs[callee_slot] = value;
    }
    CallOutcome::Value(value)
}

/// Executes `CallMethodIc`, looking up the method through `ic_index`.
pub(crate) fn call_method_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    ic_index: usize,
    instr_pc: u32,
    resume_pc: u32,
) -> CallOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return CallOutcome::Unhandled;
    };
    let caller_base = frame.reg_base as usize;
    let receiver_slot = caller_base + usize::from(a) + 1;
    let receiver = vm
        .regs
        .get(receiver_slot)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let callee = match ic::get_prop_ic(vm, host, frame.chunk, ic_index, receiver, instr_pc) {
        OpResult::Value(value) => value,
        OpResult::Caught => return CallOutcome::Caught,
        OpResult::Unhandled => return CallOutcome::Unhandled,
    };
    let callee_slot = caller_base + usize::from(a);
    if callee_slot < vm.regs.len() {
        vm.regs[callee_slot] = callee;
    }
    let site = CallSite {
        caller_base,
        a,
        argc,
        instr_pc,
        resume_pc,
    };
    dispatch_window_call(vm, host, callee, site)
}

fn invoke_closure_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    this: Value,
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
    let base = vm.regs.len();
    vm.regs
        .resize(base + max_regs.max(args.len() + 1), Value::UNDEFINED);
    vm.regs[base] = this;
    for (index, &arg) in args.iter().enumerate() {
        if base + 1 + index < vm.regs.len() {
            vm.regs[base + 1 + index] = arg;
        }
    }
    let mut flags = FRAME_IS_INVOKE;
    if strict {
        flags |= FRAME_IS_STRICT;
    }
    pin_chunk(vm, chunk);
    vm.frames.push(CallFrame {
        chunk,
        closure: callee,
        pc: 0,
        reg_base: base as u32,
        ret_dst: 0,
        argc: args.len().min(u16::MAX as usize) as u16,
        flags,
        cold_idx: u16::MAX,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    vm.run_to_completion(host)
}

pub(crate) fn call_value_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(id) = callee.as_object() else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a function",
        ));
    };
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Closure => invoke_closure_frame(vm, host, id, this, args),
        ObjectKind::NativeFn => {
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
                return Err(JsError::new(
                    ErrorKind::InternalError,
                    "native function is missing",
                ));
            };
            (native.func)(vm, host, this, args)
        }
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_call(vm, header.host_handle(), this, args)
        }
        _ => Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a function",
        )),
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
        ObjectKind::NativeFn => {
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
                return Err(JsError::new(
                    ErrorKind::InternalError,
                    "native function is missing",
                ));
            };
            (native.func)(vm, host, callee, args)
        }
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_construct(vm, header.host_handle(), callee, args)
        }
        _ => Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a constructor",
        )),
    }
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

/// Completes a `Return` instruction, handling finally completion and construction.
pub(crate) fn return_value(vm: &mut Vm, mut value: Value, instr_pc: u32) -> ReturnOutcome {
    let _ = instr_pc;
    if let Some(completion) = vm
        .frames
        .len()
        .checked_sub(1)
        .and_then(|index| exception::take_pending_completion(vm, index))
        && let PendingCompletion::Return(returned) = completion
    {
        value = returned;
    }
    let Some(frame_index) = vm.frames.len().checked_sub(1) else {
        return ReturnOutcome::Finished(value);
    };
    let frame = vm.frames[frame_index];
    if frame.has_flag(FRAME_IS_CONSTRUCT) {
        let instance = vm
            .regs
            .get(frame.reg_base as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        if !value.is_object() {
            value = instance;
        }
    }
    if vm.open_upvals_top >= frame.reg_base {
        upvalue::close_upvalues(vm, frame.reg_base);
    }
    if frame.is_entry() {
        pop_frame_cleanup(vm, frame);
        if let Some(caller) = vm.frames.last().copied() {
            let top = caller_top(vm, caller);
            restore_regs(vm, top);
        } else {
            vm.regs.clear();
        }
        return ReturnOutcome::Finished(value);
    }
    if frame.is_invoke() {
        pop_frame_cleanup(vm, frame);
        if let Some(caller) = vm.frames.last().copied() {
            let top = caller_top(vm, caller);
            restore_regs(vm, top);
        } else {
            vm.regs.clear();
        }
        return ReturnOutcome::Invoked(value);
    }
    let caller_index = frame_index.saturating_sub(1);
    let caller = vm.frames[caller_index];
    let dest = caller.reg_base as usize + usize::from(frame.ret_dst);
    if dest < vm.regs.len() {
        vm.regs[dest] = value;
    }
    pop_frame_cleanup(vm, frame);
    let top = caller_top(vm, caller);
    restore_regs(vm, top);
    ReturnOutcome::Resumed
}
