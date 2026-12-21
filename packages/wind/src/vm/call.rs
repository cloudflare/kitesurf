// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! In-loop JS call/construct dispatch, native and host calls, and frame teardown.
mod wide;
use smallvec::SmallVec;
use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, Opcode, decode_op};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, FLAG_CTOR, ObjectKind, ObjHeader, SlabClass};
use crate::host::{HostHandle, HostHooks};
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use super::frame::{
    CallFrame, CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY, FRAME_IS_INVOKE,
    FRAME_IS_STRICT, MAX_CALL_DEPTH,
};
use super::{CallOutcome, OpResult, Vm, exception, ic, property};
const ERR_NOT_FUNCTION: &str = "value is not a function";
const ERR_NOT_CONSTRUCTOR: &str = "value is not a constructor";
const ERR_NATIVE_MISSING: &str = "native function is missing";
const ERR_MAX_STACK: &str = "RuntimeLimitError: Maximum call stack size exceeded";
const ERR_NO_CHUNK: &str = "closure has no chunk";
pub(super) fn body_of(vm: &Vm, chunk: ChunkId) -> Result<&ChunkBody, JsError> {
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))
}
/// Reads `prototype` through own inline slots without invoking accessors.
pub(crate) fn fast_prototype(
    vm: &Vm,
    callee: ObjectId,
    atom: crate::atom::Atom,
) -> Option<Option<ObjectId>> {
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
pub(super) fn closure_flags(vm: &Vm, header: ObjHeader) -> Option<ChunkFlags> {
    let chunk = vm.heap.closures.get_raw(header.payload as u32)?.chunk?;
    body_of(vm, chunk).ok().map(|body| body.flags)
}
pub(super) fn chunk_is_derived_ctor(vm: &Vm, chunk: ChunkId) -> bool {
    body_of(vm, chunk)
        .ok()
        .is_some_and(|b| b.flags.has(ChunkFlags::DERIVED_CTOR))
}
pub(super) fn is_default_derived_ctor(vm: &Vm, callee: ObjectId, chunk: ChunkId) -> bool {
    vm.heap.header(callee).aux_u32 == 1
        && body_of(vm, chunk).is_ok_and(|body| {
            body.flags.has(ChunkFlags::DERIVED_CTOR)
                && body.code.len() == 2
                && decode_op(body.code[0]) == Opcode::LoadPrim
                && decode_op(body.code[1]) == Opcode::Return
                && body.param_count == 0
                && body.consts.is_empty()
                && body.atoms.is_empty()
                && body.ics.is_empty()
                && body.upvalues.is_empty()
                && body.handlers.is_empty()
                && body.child_chunks.is_empty()
        })
}
pub(super) fn pin_chunk(vm: &mut Vm, chunk: ChunkId) {
    if let Some(entry) = vm.chunks.get_mut(chunk) {
        entry.active_frames = entry.active_frames.saturating_add(1);
        if let Some(body) = entry.as_resident_mut() {
            body.flags.0 |= ChunkFlags::HAS_RUN;
        }
    }
}
fn closure_chunk(vm: &Vm, closure: ObjectId) -> Option<ChunkId> {
    let header = vm.heap.header(closure);
    vm.heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
}
fn chunk_layout(vm: &Vm, chunk: ChunkId) -> Result<(usize, bool, bool, bool, bool, bool), JsError> {
    let body = body_of(vm, chunk)?;
    Ok((
        usize::from(body.max_regs).max(1),
        body.flags.has(ChunkFlags::STRICT),
        body.flags.has(ChunkFlags::ARROW),
        body.flags.has(ChunkFlags::GENERATOR),
        body.flags.has(ChunkFlags::ASYNC),
        body.flags.has(ChunkFlags::DERIVED_CTOR),
    ))
}
fn coerce_sloppy_this(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    strict: bool,
    arrow: bool,
) -> Result<Value, JsError> {
    if strict || arrow || this.is_object() {
        return Ok(this);
    }
    if this.is_nullish() {
        return Ok(vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object));
    }
    let boxed = crate::builtins::number::box_primitive(vm, host, this)?;
    Ok(if boxed.is_undefined() { this } else { boxed })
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
pub(super) fn restore_regs(vm: &mut Vm, top: usize) {
    if vm.regs.len() < top {
        vm.regs.resize(top, Value::UNDEFINED);
    } else {
        vm.regs.truncate(top);
    }
}
/// Pushes a plain JS closure frame when the callee needs no cold state.
#[inline(always)]
pub(crate) fn push_closure_fast(
    vm: &mut Vm,
    callee: ObjectId,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> Option<(ChunkId, usize)> {
    if vm.frames.is_empty() || vm.frames.len() >= MAX_CALL_DEPTH || wide::caller_is_wide(vm) {
        return None;
    }
    let (kind, _) = vm.heap.kind_payload_of(callee);
    if kind != ObjectKind::Closure {
        return None;
    }
    let chunk = closure_chunk(vm, callee)?;
    let (max_regs, strict, arrow, generator, is_async, _) = chunk_layout(vm, chunk).ok()?;
    if generator || is_async || vm.heap.header(callee).flags & FLAG_CTOR != 0 {
        return None;
    }
    let new_base = caller_base + usize::from(a) + 1;
    if !strict && !arrow {
        let this = *vm.regs.get(new_base)?;
        if this.is_nullish() {
            vm.regs[new_base] = Value::from_object(vm.global_object?);
        } else if !this.is_object() {
            return None;
        }
    }
    pin_chunk(vm, chunk);
    let first_free = new_base + 1 + usize::from(argc);
    reserve_frame_regs(vm, new_base, max_regs, first_free);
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
    if vm.frames.is_empty() || vm.frames.len() >= MAX_CALL_DEPTH || wide::caller_is_wide(vm) {
        return None;
    }
    let (kind, _) = vm.heap.kind_payload_of(callee);
    if kind != ObjectKind::Closure {
        return None;
    }
    let chunk = closure_chunk(vm, callee)?;
    let (max_regs, strict, _, generator, is_async, derived) = chunk_layout(vm, chunk).ok()?;
    if generator || is_async || derived || !super::call_cold::closure_is_constructor(vm, callee) {
        return None;
    }
    let proto = fast_prototype(vm, callee, vm.atom_prototype)?.or(vm.intrinsics.object_proto);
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
pub(crate) use super::call_cold::{
    construct_value, create_class, pop_frame_after_panic, pop_frame_for_unwind, return_value,
};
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
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return Err(JsError::new(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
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
    let nested = !vm.frames.is_empty();
    if !nested {
        vm.regs.clear();
    }
    let base = vm.regs.len();
    let size = max_regs.max(args.len() + 1);
    ensure_regs(vm, base + size);
    vm.regs[base] = this;
    vm.regs[base + 1..base + 1 + args.len()].copy_from_slice(args);
    let required = 1 + param_count;
    for slot in base + 1 + args.len()..base + required.min(size) {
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
        reg_base: base as u32,
        ret_dst: 0,
        argc: args.len().min(u16::MAX as usize) as u16,
        flags,
        cold_idx: u16::MAX,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    Ok(())
}
pub(super) fn is_host_callable(header: &ObjHeader) -> bool {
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
    let Some(chunk) = closure_chunk(vm, callee) else {
        let error = JsError::new(ErrorKind::InternalError, "closure has no chunk");
        return fail_call(vm, instr_pc, error);
    };
    let (max_regs, strict, arrow, generator, is_async, derived) = match chunk_layout(vm, chunk) {
        Ok(layout) => layout,
        Err(error) => return fail_call(vm, instr_pc, error),
    };
    if construct {
        if !super::call_cold::closure_is_constructor(vm, callee) {
            return fail_kind(vm, instr_pc, ErrorKind::TypeError, ERR_NOT_CONSTRUCTOR);
        }
    } else if header.flags & FLAG_CTOR != 0 {
        return fail_kind(vm, instr_pc, ErrorKind::TypeError, ERR_NOT_CONSTRUCTOR);
    }
    if generator || is_async {
        if construct {
            return fail_kind(vm, instr_pc, ErrorKind::TypeError, ERR_NOT_CONSTRUCTOR);
        }
        let this = vm
            .regs
            .get(caller_base + usize::from(a) + 1)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        let this = match coerce_sloppy_this(vm, host, this, strict, arrow) {
            Ok(value) => value,
            Err(error) => return fail_call(vm, instr_pc, error),
        };
        let args = read_call_args(vm, caller_base + usize::from(a) + 2, argc);
        let result = if generator {
            super::iter::create_suspended_generator(vm, host, callee, this, &args, u16::from(argc))
        } else {
            super::dispatch_cold::call_async_closure(
                vm, host, callee, chunk, max_regs, strict, this, &args,
            )
        };
        let value = match result {
            Ok(value) => value,
            Err(error) => return fail_call(vm, instr_pc, error),
        };
        set_reg(vm, caller_base + usize::from(a), value);
        return CallOutcome::Value(value);
    }
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return fail_kind(vm, instr_pc, ErrorKind::RangeError, ERR_MAX_STACK);
    }
    let Some(caller_frame) = vm.frames.last_mut() else {
        return fail_kind(vm, instr_pc, ErrorKind::InternalError, "no caller frame");
    };
    caller_frame.pc = resume_pc;
    if construct {
        let args = read_call_args(vm, caller_base + usize::from(a) + 1, argc);
        let new_target = Value::from_object(callee);
        match super::call_cold::construct_default_derived(
            vm, host, callee, chunk, &args, new_target,
        ) {
            Ok(Some(value)) => {
                set_reg(vm, caller_base + usize::from(a), value);
                return CallOutcome::Value(value);
            }
            Ok(None) => {}
            Err(error) => return fail_call(vm, instr_pc, error),
        }
    }
    let window_base = caller_base + usize::from(a) + usize::from(!construct);
    let new_base = wide::place_call_window(vm, caller_base, window_base, argc, max_regs);
    let mut cold_idx = u16::MAX;
    let mut flags = 0u16;
    if strict {
        flags |= FRAME_IS_STRICT;
    }
    if !construct {
        let raw = vm.regs[new_base];
        let bound = match coerce_sloppy_this(vm, host, raw, strict, arrow) {
            Ok(value) => value,
            Err(error) => return fail_call(vm, instr_pc, error),
        };
        vm.regs[new_base] = bound;
    }
    if construct {
        flags |= FRAME_IS_CONSTRUCT;
        let needs_super = derived && body_of(vm, chunk).ok().is_some_and(|b| b.code.len() == 2);
        if needs_super {
            vm.regs[new_base] = Value::EMPTY;
        } else {
            let proto_atom = vm.atom_prototype;
            let proto = property::get_property(vm, host, Value::from_object(callee), proto_atom)
                .ok()
                .and_then(|value| value.as_object())
                .or(vm.intrinsics.object_proto);
            let mut instance_header = ObjHeader::new(ObjectKind::Ordinary);
            instance_header.shape = ShapeId::EMPTY;
            instance_header.proto = proto;
            let instance_id = vm.rooted_alloc_object(SlabClass::Class3, instance_header);
            vm.regs[new_base] = Value::from_object(instance_id);
        }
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
    pin_chunk(vm, chunk);
    if derived && construct {
        vm.open_upvals_top = vm.open_upvals_top.max(new_base as u32 + 1);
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
    CallOutcome::Pushed
}
fn fail_call(vm: &mut Vm, instr_pc: u32, error: JsError) -> CallOutcome {
    match exception::raise_error(vm, instr_pc, error) {
        OpResult::Caught => CallOutcome::Caught,
        _ => CallOutcome::Unhandled,
    }
}
fn fail_kind(vm: &mut Vm, instr_pc: u32, kind: ErrorKind, message: &str) -> CallOutcome {
    fail_call(vm, instr_pc, JsError::new(kind, message))
}
fn set_reg(vm: &mut Vm, slot: usize, value: Value) {
    if slot < vm.regs.len() {
        vm.regs[slot] = value;
    }
}
fn current_site(
    vm: &Vm,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> Option<(CallSite, CallFrame)> {
    let frame = vm.frames.last().copied()?;
    let caller_base = frame.reg_base as usize;
    Some((
        CallSite {
            caller_base,
            a,
            argc,
            instr_pc,
            resume_pc,
        },
        frame,
    ))
}
#[inline(always)]
fn read_call_args(vm: &Vm, start: usize, argc: u8) -> SmallVec<[Value; 8]> {
    let end = (start + usize::from(argc)).min(vm.regs.len());
    let mut args = SmallVec::new();
    if let Some(slice) = vm.regs.get(start..end) {
        for &value in slice {
            args.push(value);
        }
    }
    args
}
#[inline(always)]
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
        ..
    } = site;
    let Some(callee_id) = callee.as_object() else {
        return fail_kind(vm, instr_pc, ErrorKind::TypeError, ERR_NOT_FUNCTION);
    };
    let Some(cell) = vm.heap.cells.get(callee_id.raw() as usize + 1) else {
        return fail_kind(vm, instr_pc, ErrorKind::TypeError, ERR_NOT_FUNCTION);
    };
    let word3 = cell[1];
    let kind = ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8);
    if kind == ObjectKind::Closure {
        return push_js_frame(vm, host, callee_id, site, false);
    }
    let payload = cell[0] as u32;
    let this = vm
        .regs
        .get(caller_base + usize::from(a) + 1)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let args = read_call_args(vm, caller_base + usize::from(a) + 2, argc);
    let result = match kind {
        ObjectKind::NativeFn => {
            let aux = (word3 >> 32) as u32;
            let Some(native) = vm.natives.get(aux as usize).copied() else {
                return fail_kind(vm, instr_pc, ErrorKind::InternalError, ERR_NATIVE_MISSING);
            };
            (native.func)(vm, host, this, &args)
        }
        ObjectKind::Host if word3 & u64::from(FLAG_CALLABLE) != 0 => {
            host.host_call(vm, HostHandle::new(payload), this, &args)
        }
        ObjectKind::Proxy => crate::builtins::proxy::proxy_apply(vm, host, callee_id, this, &args),
        _ => Err(JsError::new(ErrorKind::TypeError, ERR_NOT_FUNCTION)),
    };
    let value = match result {
        Ok(value) => value,
        Err(error) => return fail_call(vm, instr_pc, error),
    };
    set_reg(vm, caller_base + usize::from(a), value);
    CallOutcome::Value(value)
}
/// Dispatches a known callee value through the caller's overlapping window.
#[inline(always)]
pub(crate) fn call_known(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> CallOutcome {
    let ks = super::op_stats::describe(vm, callee); vm.stats.slow("call_known callee", ks);
    let Some((site, _)) = current_site(vm, a, argc, instr_pc, resume_pc) else {
        return CallOutcome::Unhandled;
    };
    dispatch_window_call(vm, host, callee, site)
}
/// Executes `Call` against the caller's overlapping window.
#[inline(always)]
pub(crate) fn call_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> CallOutcome {
    vm.stats.slow("call_ic", 0);
    let Some((site, _)) = current_site(vm, a, argc, instr_pc, resume_pc) else {
        return CallOutcome::Unhandled;
    };
    let slot = site.caller_base + usize::from(a);
    let callee = vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED);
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
    vm.stats.slow("construct_ic", 0);
    let Some((site, _)) = current_site(vm, a, argc, instr_pc, resume_pc) else {
        return CallOutcome::Unhandled;
    };
    let callee_slot = site.caller_base + usize::from(a);
    let callee = vm
        .regs
        .get(callee_slot)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let Some(callee_id) = callee.as_object() else {
        return fail_kind(vm, instr_pc, ErrorKind::TypeError, ERR_NOT_CONSTRUCTOR);
    };
    let header = vm.heap.header(callee_id);
    if header.kind == ObjectKind::Closure {
        return push_js_frame(vm, host, callee_id, site, true);
    }
    let args = read_call_args(vm, site.caller_base + usize::from(a) + 1, argc);
    let result = match header.kind {
        ObjectKind::NativeFn => {
            if header.flags & FLAG_CTOR == 0 || header.flags & FLAG_NON_CONSTRUCTIBLE != 0 {
                return fail_kind(vm, instr_pc, ErrorKind::TypeError, ERR_NOT_CONSTRUCTOR);
            }
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
                return fail_kind(vm, instr_pc, ErrorKind::InternalError, ERR_NATIVE_MISSING);
            };
            (native.func)(vm, host, callee, &args)
        }
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_construct(vm, header.host_handle(), callee, &args)
        }
        ObjectKind::Proxy => {
            crate::builtins::proxy::proxy_construct(vm, host, callee_id, &args, callee)
        }
        _ => Err(JsError::new(ErrorKind::TypeError, ERR_NOT_CONSTRUCTOR)),
    };
    let value = match result {
        Ok(value) => value,
        Err(error) => return fail_call(vm, instr_pc, error),
    };
    set_reg(vm, callee_slot, value);
    CallOutcome::Value(value)
}
/// Calls a host object method in one crossing; `None` falls back to get+call.
fn host_method_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    site: CallSite,
    receiver: Value,
) -> Option<CallOutcome> {
    let receiver_id = receiver.as_object()?;
    let header = vm.heap.header(receiver_id);
    if header.kind != ObjectKind::Host {
        return None;
    }
    let key = body_of(vm, chunk)
        .ok()
        .and_then(|body| body.ics.get(ic_index))
        .map(|cache| cache.atom)?;
    let CallSite {
        caller_base,
        a,
        argc,
        instr_pc,
        ..
    } = site;
    let args = read_call_args(vm, caller_base + usize::from(a) + 2, argc);
    let result = host.host_call_method(vm, header.host_handle(), receiver, key, &args)?;
    let value = match result {
        Ok(value) => value,
        Err(error) => return Some(fail_call(vm, instr_pc, error)),
    };
    set_reg(vm, caller_base + usize::from(a), value);
    Some(CallOutcome::Value(value))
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
    if let Some(cache) = vm.frames.last().and_then(|f| vm.chunks.get(f.chunk)).and_then(|c| c.as_resident()).and_then(|b| b.ics.get(ic_index)).copied() { vm.stats.slow("call_method name", cache.atom.0); }
    let base = vm.frames.last().map_or(0, |f| f.reg_base as usize); let recv = vm.regs.get(base + usize::from(a) + 1).copied().unwrap_or(Value::UNDEFINED);
    let ks = super::op_stats::describe(vm, recv); vm.stats.slow("call_method kind", ks);
    let Some((site, frame)) = current_site(vm, a, argc, instr_pc, resume_pc) else {
        return CallOutcome::Unhandled;
    };
    let receiver_slot = site.caller_base + usize::from(a) + 1;
    let receiver = vm
        .regs
        .get(receiver_slot)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    if let Some(outcome) = host_method_call(vm, host, frame.chunk, ic_index, site, receiver) {
        return outcome;
    }
    let callee = match ic::get_prop_ic(vm, host, frame.chunk, ic_index, receiver, instr_pc) {
        OpResult::Value(value) => value,
        OpResult::Caught => return CallOutcome::Caught,
        OpResult::Unhandled => return CallOutcome::Unhandled,
    };
    set_reg(vm, site.caller_base + usize::from(a), callee);
    dispatch_window_call(vm, host, callee, site)
}
/// Pushes a Rust-invoked closure frame with `this` and arguments in registers.
pub(super) fn push_invoke_frame(
    vm: &mut Vm,
    callee: ObjectId,
    chunk: ChunkId,
    max_regs: usize,
    strict: bool,
    this: Value,
    args: &[Value],
) -> Result<(), JsError> {
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    }
    let base = vm.regs.len();
    vm.regs
        .resize(base + max_regs.max(args.len() + 1), Value::UNDEFINED);
    vm.regs[base] = this;
    for (index, &arg) in args.iter().enumerate() {
        vm.regs[base + 1 + index] = arg;
    }
    let flags = if strict {
        FRAME_IS_INVOKE | FRAME_IS_STRICT
    } else {
        FRAME_IS_INVOKE
    };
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
    Ok(())
}
fn invoke_closure_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(chunk) = closure_chunk(vm, callee) else {
        return Err(JsError::new(ErrorKind::InternalError, ERR_NO_CHUNK));
    };
    if vm.heap.header(callee).flags & FLAG_CTOR != 0 {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Class constructor cannot be invoked without 'new'",
        ));
    }
    let (max_regs, strict, arrow, generator, is_async, _) = chunk_layout(vm, chunk)?;
    let this = coerce_sloppy_this(vm, host, this, strict, arrow)?;
    if generator {
        let argc = args.len().min(u16::MAX as usize) as u16;
        return super::iter::create_suspended_generator(vm, host, callee, this, args, argc);
    }
    if is_async {
        return super::dispatch_cold::call_async_closure(
            vm, host, callee, chunk, max_regs, strict, this, args,
        );
    }
    push_invoke_frame(vm, callee, chunk, max_regs, strict, this, args)?;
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
        return Err(JsError::new(ErrorKind::TypeError, ERR_NOT_FUNCTION));
    };
    let Some(guard) = super::NativeCallGuard::enter(vm) else {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    };
    let vm = &mut *guard.vm;
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Closure => invoke_closure_frame(vm, host, id, this, args),
        ObjectKind::NativeFn => {
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
                return Err(JsError::new(ErrorKind::InternalError, ERR_NATIVE_MISSING));
            };
            (native.func)(vm, host, this, args)
        }
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_call(vm, header.host_handle(), this, args)
        }
        ObjectKind::Proxy => crate::builtins::proxy::proxy_apply(vm, host, id, this, args),
        _ => Err(JsError::new(ErrorKind::TypeError, ERR_NOT_FUNCTION)),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::Atom;
    use crate::compiler::bytecode::{InlineCache, Opcode, encode_abc, encode_abx};
    #[derive(Default)]
    struct MethodHost {
        disabled: bool,
        get_value: Value,
        method_calls: u32,
        get_calls: u32,
        call_calls: u32,
        last: Option<(Atom, HostHandle, Value, Option<i32>)>,
    }
    impl HostHooks<Vm> for MethodHost {
        fn host_call_method(
            &mut self,
            _vm: &mut Vm,
            h: HostHandle,
            recv: Value,
            key: Atom,
            args: &[Value],
        ) -> Option<Result<Value, JsError>> {
            self.method_calls += 1;
            self.last = Some((key, h, recv, args.first().and_then(|value| value.as_i32())));
            if self.disabled {
                return None;
            }
            let value = args.first().and_then(|value| value.as_i32()).unwrap_or(0);
            Some(Ok(Value::from_i32(value + 100)))
        }
        fn host_get_prop(
            &mut self,
            _vm: &mut Vm,
            _h: HostHandle,
            _recv: Value,
            _key: Atom,
        ) -> Result<Value, JsError> {
            self.get_calls += 1;
            Ok(self.get_value)
        }
        fn host_call(
            &mut self,
            _vm: &mut Vm,
            _h: HostHandle,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            self.call_calls += 1;
            Ok(Value::from_i32(55))
        }
    }
    fn method_chunk(vm: &mut Vm, receiver: Value, atom: Atom, arg: i32) -> ChunkId {
        let mut chunk = ChunkBody {
            max_regs: 4,
            code: vec![
                encode_abx(Opcode::LoadConst, 1, 0),
                encode_abx(Opcode::LoadSmi, 2, arg as u16),
                encode_abc(Opcode::CallMethodIc, 0, 1, 0),
                encode_abx(Opcode::Return, 0, 0),
            ],
            ..ChunkBody::default()
        };
        chunk.consts.push(receiver);
        chunk.ics.push(InlineCache::new(atom));
        vm.register_chunk(chunk)
    }
    #[test]
    fn call_method_ic_prefers_host_call_method() {
        let mut vm = Vm::new();
        let atom = vm.intern("step");
        let receiver = vm.alloc_host_object(HostHandle::new(5), false);
        vm.root_temp(receiver);
        let mut host = MethodHost::default();
        let chunk = method_chunk(&mut vm, receiver, atom, 7);
        let result = vm
            .execute_chunk(chunk, Value::UNDEFINED, &[], &mut host)
            .expect("host method call");
        assert_eq!(result, Value::from_i32(107));
        assert_eq!(
            (host.method_calls, host.get_calls, host.call_calls),
            (1, 0, 0)
        );
        assert_eq!(
            host.last,
            Some((atom, HostHandle::new(5), receiver, Some(7)))
        );
    }
    #[test]
    fn call_method_ic_falls_back_when_host_returns_none() {
        let mut vm = Vm::new();
        let atom = vm.intern("step");
        let receiver = vm.alloc_host_object(HostHandle::new(5), false);
        let callable = vm.alloc_host_object(HostHandle::new(7), true);
        vm.root_temp(receiver);
        vm.root_temp(callable);
        let mut host = MethodHost {
            disabled: true,
            get_value: callable,
            ..MethodHost::default()
        };
        let chunk = method_chunk(&mut vm, receiver, atom, 3);
        let result = vm
            .execute_chunk(chunk, Value::UNDEFINED, &[], &mut host)
            .expect("host fallback call");
        assert_eq!(result, Value::from_i32(55));
        assert_eq!(
            (host.method_calls, host.get_calls, host.call_calls),
            (1, 1, 1)
        );
    }
    #[test]
    fn async_calls_return_promises() {
        let mut engine = crate::Engine::new().expect("engine");
        let setup = r#"
            var rejected = 0, awaited = 0, flat = 0, err = "", arrowErr = "";
            (async () => { throw 1; })().catch(e => { rejected = e; });
            (async () => { awaited = await 41 + 1; })();
            async function g() { return Promise.resolve(7); }
            g().then(v => { flat = v; });
            try { new (async function () {})(); } catch (e) { err = e.name; }
            try { new (async () => {})(); } catch (e) { arrowErr = e.name; }
            var isPromise = (async () => 42)() instanceof Promise;
        "#;
        engine.eval_script(setup).expect("setup");
        let mut eval = |src: &str| engine.eval_script(src).expect("eval");
        let checks = "[isPromise, rejected, awaited, flat, err, arrowErr].join('|')";
        assert_eq!(eval(checks), "true|1|42|7|TypeError|TypeError");
        assert_eq!(eval("(function () { return 5; })()"), "5");
    }
    #[test]
    fn sloppy_this_coercion_binds_global_and_boxes_primitives() {
        let mut engine = crate::Engine::new().expect("engine");
        let setup = r#"
            var obj = {};
            var bare = (function () { return this; })();
            function setGlobal() { this.p2 = 1; }
            setGlobal();
            var boxed = (function () { return this; }).call("s");
            var nullish = (function () { return this; }).apply(null, []);
            var nested = (function () { return (function () { return this; })(); })();
            var arrow = (function () { return () => this; }).call(obj);
            var strictUndef = (function () { "use strict"; return this; })();
            var strictPrim = (function () { "use strict"; return this; }).call(1);
        "#;
        engine.eval_script(setup).expect("setup");
        let mut eval = |src: &str| engine.eval_script(src).expect("eval");
        let checks = "[bare === globalThis, globalThis.p2, typeof boxed, boxed.valueOf(), \
            nullish === globalThis, nested === globalThis, arrow() === obj, \
            strictUndef === undefined, strictPrim === 1].join('|')";
        assert_eq!(eval(checks), "true|1|object|s|true|true|true|true|true");
    }
}
