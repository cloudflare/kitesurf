// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls that stay in the interpreter loop. Each looks the callee up once and hands the loop
//! what it found, because a short function costs less than finding its parts again.

use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::compiler::bytecode::ChunkFlags;
use crate::heap::{FLAG_CTOR, ObjHeader, ObjectKind};
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::super::Vm;
use super::super::call_cold::BOUND_CHUNK_FLAG;
use super::super::dispatch_cold::{Pin, ends_safely};
use super::super::frame::{
    CallFrame, CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_STRICT, MAX_CALL_DEPTH,
};
use super::{fast_prototype, instance, reserve_frame_regs};

/// Pushes a plain JS closure frame when the callee needs no cold state.
#[inline(always)]
pub(crate) fn push_closure_fast(
    vm: &mut Vm,
    pin: &mut Pin,
    callee: ObjectId,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> Option<(ChunkId, usize)> {
    if pin.wide || vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let (kind, payload, header_flags) = vm.heap.callee_words(callee);
    if kind != ObjectKind::Closure || header_flags & FLAG_CTOR != 0 {
        return None;
    }
    let closure = vm.heap.closures.get_raw(payload)?;
    let chunk = closure.chunk?;
    let entry = vm.chunks.get_mut(chunk)?;
    let checked = entry.checked;
    let body = entry.as_resident_mut()?;
    let flags = body.flags.0;
    const OTHER: u16 = ChunkFlags::GENERATOR | ChunkFlags::ASYNC | BOUND_CHUNK_FLAG;
    if flags & OTHER != 0 || !(checked || ends_safely(body)) {
        return None;
    }
    let new_base = caller_base + usize::from(a) + 1;
    if flags & (ChunkFlags::STRICT | ChunkFlags::ARROW) == 0 {
        let this = *vm.regs.get(new_base)?;
        if this.is_nullish() {
            vm.regs[new_base] = Value::from_object(vm.global_object?);
        } else if !this.is_object() {
            return None;
        }
    }
    let max_regs = usize::from(body.max_regs).max(1);
    let first_free = new_base + 1 + usize::from(argc);
    body.flags.0 |= ChunkFlags::HAS_RUN;
    pin.enter(body, &closure.upvalues);
    entry.checked = true;
    entry.active_frames = entry.active_frames.saturating_add(1);
    reserve_frame_regs(vm, new_base, max_regs, first_free);
    pin.reload_regs(vm);
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = resume_pc;
    }
    let strict = flags & ChunkFlags::STRICT != 0;
    vm.frames.push(CallFrame {
        chunk,
        closure: callee,
        pc: 0,
        reg_base: new_base as u32,
        ret_dst: u16::from(a),
        argc: u16::from(argc),
        flags: if strict { FRAME_IS_STRICT } else { 0 },
        cold_idx: u16::MAX,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    Some((chunk, new_base))
}

/// Pushes a constructor frame with a fast prototype lookup and allocation.
#[inline]
pub(crate) fn push_construct_fast(
    vm: &mut Vm,
    pin: &mut Pin,
    callee: ObjectId,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> Option<(ChunkId, usize)> {
    if pin.wide || vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let (kind, payload, header_flags) = vm.heap.callee_words(callee);
    if kind != ObjectKind::Closure || header_flags & FLAG_NON_CONSTRUCTIBLE != 0 {
        return None;
    }
    const OTHER: u16 = ChunkFlags::ARROW
        | ChunkFlags::GENERATOR
        | ChunkFlags::ASYNC
        | ChunkFlags::METHOD
        | ChunkFlags::DERIVED_CTOR
        | BOUND_CHUNK_FLAG;
    let chunk = vm.heap.closures.get_raw(payload)?.chunk?;
    let flags = vm.chunks.get(chunk)?.as_resident()?.flags.0;
    // `closure_is_constructor` decides the same from the closure and its chunk. Both are
    // already at hand here, and it would have to find them again.
    let unmarked = flags & ChunkFlags::CONSTRUCTOR != 0 && header_flags & FLAG_CTOR == 0;
    if flags & OTHER != 0 || unmarked {
        return None;
    }
    let proto = fast_prototype(vm, callee, vm.atom_prototype)?.or(vm.intrinsics.object_proto);
    let closure = vm.heap.closures.get_raw(payload)?;
    let entry = vm.chunks.get_mut(chunk)?;
    let checked = entry.checked;
    let body = entry.as_resident_mut()?;
    if !(checked || ends_safely(body)) {
        return None;
    }
    let new_base = caller_base + usize::from(a);
    let max_regs = usize::from(body.max_regs).max(1);
    let first_free = new_base + 1 + usize::from(argc);
    body.flags.0 |= ChunkFlags::HAS_RUN;
    pin.enter(body, &closure.upvalues);
    entry.checked = true;
    entry.active_frames = entry.active_frames.saturating_add(1);
    reserve_frame_regs(vm, new_base, max_regs, first_free);
    let mut instance_header = ObjHeader::new(ObjectKind::Ordinary);
    instance_header.shape = ShapeId::EMPTY;
    instance_header.proto = proto;
    let class = instance::class_for(vm, proto);
    let instance_id = vm.rooted_alloc_object(class, instance_header);
    vm.regs[new_base] = Value::from_object(instance_id);
    pin.reload_regs(vm);
    pin.reload_cells(vm);
    let cold_idx = vm.cold_frames.len() as u16;
    let mut cold = CallFrameCold::new();
    cold.new_target = Value::from_object(callee);
    vm.cold_frames.push(cold);
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = resume_pc;
    }
    let mut frame_flags = FRAME_IS_CONSTRUCT | FRAME_HAS_COLD;
    if flags & ChunkFlags::STRICT != 0 {
        frame_flags |= FRAME_IS_STRICT;
    }
    vm.frames.push(CallFrame {
        chunk,
        closure: callee,
        pc: 0,
        reg_base: new_base as u32,
        ret_dst: u16::from(a),
        argc: u16::from(argc),
        flags: frame_flags,
        cold_idx,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    Some((chunk, new_base))
}
