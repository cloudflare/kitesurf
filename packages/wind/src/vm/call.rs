// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! In-loop JS call/construct dispatch, native and host calls, and frame teardown.
mod accessor;
mod callback;
mod enter;
mod forward;
mod leave;
mod start;
pub(crate) mod instance;
mod super_call;
use smallvec::SmallVec;
use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, Entry, Opcode, decode_op};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, FLAG_CTOR, ObjectKind, ObjHeader};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use super::frame::{
    CallFrame, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY, FRAME_IS_GUARDED, FRAME_IS_INVOKE,
    FRAME_IS_SAMPLED, MAX_CALL_DEPTH,
};
use super::{CallOutcome, NativeFn, OpResult, Vm, exception, ic, property};
use start::{find, push};
const ERR_NOT_FUNCTION: &str = "value is not a function";
const ERR_NOT_CONSTRUCTOR: &str = "value is not a constructor";
const ERR_NATIVE_MISSING: &str = "native function is missing";
pub(crate) const ERR_MAX_STACK: &str = "RuntimeLimitError: Maximum call stack size exceeded";
const ERR_NO_CHUNK: &str = "closure has no chunk";
const ERR_NO_END: &str = "instruction pointer out of bounds";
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
fn closure_chunk(vm: &Vm, closure: ObjectId) -> Option<ChunkId> {
    let header = vm.heap.header(closure);
    vm.heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
}
fn chunk_layout(vm: &Vm, chunk: ChunkId) -> Result<(bool, bool, bool, bool, bool), JsError> {
    let body = body_of(vm, chunk)?;
    Ok((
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
pub(crate) use accessor::{enter_field_init, enter_getter, enter_setter};
pub(crate) use callback::{Callback, finish_invoked, with_callback};
pub(crate) use enter::{push_closure_fast, push_construct_fast};
pub(crate) use forward::apply_arguments;
pub(crate) use leave::fast_return;
pub(crate) use start::{Place, closure_payload, push_frame, push_generator, restart_frame};
pub(crate) use super_call::push_super;
pub(crate) use super::call_cold::{
    construct_value, create_class, pop_frame_after_panic, pop_frame_for_unwind, return_value,
};
pub(crate) fn pop_frame_cleanup(vm: &mut Vm, frame: CallFrame) {
    exception::pop_cold_frame(
        vm,
        vm.frames.len().saturating_sub(1),
        frame.has_cold(),
        frame.cold_idx,
    );
    vm.frames.pop();
}
/// Pushes a frame for a call from Rust, above all registers that are in use.
pub(super) fn push_from_rust(
    vm: &mut Vm,
    chunk: ChunkId,
    closure: ObjectId,
    flags: u16,
    this: Value,
    args: &[Value],
) -> Result<(), JsError> {
    let index = vm.heap.header(closure).payload as u32;
    let Some(target) = find(vm, closure, index, chunk, Entry::RUNS) else {
        body_of(vm, chunk)?;
        return Err(JsError::new(ErrorKind::InternalError, ERR_NO_END));
    };
    let base = vm.register_top();
    let place = Place {
        flags,
        ..Place::new(base, args.len())
    };
    push(vm, &target, place);
    vm.regs[base] = this;
    vm.regs[base + 1..=base + args.len()].copy_from_slice(args);
    Ok(())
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
    let closure = super::make_closure_value(vm, chunk);
    push_from_rust(vm, chunk, closure, FRAME_IS_ENTRY, this, args)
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
    let (strict, arrow, generator, is_async, derived) = match chunk_layout(vm, chunk) {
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
            super::iter::create_suspended_generator(
                vm,
                host,
                callee,
                this,
                &args,
                u16::from(argc),
                false,
            )
        } else {
            super::iter::call_async_fn(vm, host, callee, this, &args)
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
    if construct
        && is_default_derived_ctor(vm, callee, chunk)
        && super_call::push_inherited(vm, callee, site)
    {
        return CallOutcome::Pushed;
    }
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
    let window = caller_base + usize::from(a) + usize::from(!construct);
    let (this, flags) = if !construct {
        let receiver = vm.regs[window];
        match coerce_sloppy_this(vm, host, receiver, strict, arrow) {
            Ok(this) => (this, 0),
            Err(error) => return fail_call(vm, instr_pc, error),
        }
    } else if derived {
        (Value::EMPTY, FRAME_IS_CONSTRUCT | FRAME_IS_SAMPLED)
    } else {
        let proto_atom = vm.atom_prototype;
        let proto = property::get_property(vm, host, Value::from_object(callee), proto_atom)
            .ok()
            .and_then(|value| value.as_object())
            .or(vm.intrinsics.object_proto);
        let (instance, sampled) = instance::create(vm, proto);
        (instance, FRAME_IS_CONSTRUCT | sampled)
    };
    // The callee must not overwrite locals above the call window. Its arguments move only now,
    // since nothing keeps them alive between leaving that window and belonging to its frame.
    let wide = vm
        .frames
        .last()
        .is_some_and(|caller| caller.call_depth() == 0);
    let base = if wide { vm.register_top() } else { window };
    let place = Place {
        ret_dst: u16::from(a),
        flags,
        ..Place::new(base, usize::from(argc))
    };
    push_frame(vm, chunk, callee, place);
    if wide {
        vm.regs
            .copy_within(window + 1..=window + usize::from(argc), base + 1);
    }
    vm.regs[base] = this;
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
/// What `call_other` leaves to its caller: nothing, or a call of this function with this many
/// arguments. That call can nest, and the frame of `call_other` must be gone by then.
enum Other {
    Done(CallOutcome),
    Call(ObjectId, u8),
}
/// Calls closures, and finds out where `call`, `apply` and bound functions lead to. Reports values
/// that are no objects, too.
#[inline(never)]
fn call_other(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> Other {
    let Some((site, _)) = current_site(vm, a, argc, instr_pc, resume_pc) else {
        return Other::Done(CallOutcome::Unhandled);
    };
    let Some(callee) = callee.as_object() else {
        let outcome = fail_kind(vm, instr_pc, ErrorKind::TypeError, ERR_NOT_FUNCTION);
        return Other::Done(outcome);
    };
    let (callee, site) = forward::resolve(vm, callee, site);
    if vm.heap.kind_of(callee) != ObjectKind::Closure {
        return Other::Call(callee, site.argc);
    }
    // The target of `call`, `apply` or `bind` has not been tried yet, nor has a method that
    // the inline cache did not know.
    let depth = vm.frames.last().map_or(0, CallFrame::call_depth);
    if enter::push_call(vm, depth, callee, site).is_some() {
        return Other::Done(CallOutcome::Pushed);
    }
    Other::Done(push_js_frame(vm, host, callee, site, false))
}
/// What the realm knows about a built-in function. One read of its object tells the kind, too.
#[inline(always)]
fn native_of(vm: &Vm, callee: ObjectId) -> Option<NativeFn> {
    let &[_, word] = vm.heap.cells.get(callee.raw() as usize + 1)?;
    if (word >> 16) & 0xFF != ObjectKind::NativeFn as u64 {
        return None;
    }
    vm.natives.get((word >> 32) as usize).copied()
}
/// Calls whatever `callee` is, with the arguments in the caller's window. This frame is repeated
/// for every callback that nests, so lists and errors belong into the functions it calls.
#[inline(never)]
pub(crate) fn call_known(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> CallOutcome {
    let Some(caller) = vm.frames.last() else {
        return CallOutcome::Unhandled;
    };
    let window = caller.reg_base as usize + usize::from(a);
    let direct = callee
        .as_object()
        .filter(|&id| !forward::may_forward(vm, id));
    let (id, argc) = match direct {
        Some(id) => (id, argc),
        None => match call_other(vm, host, callee, a, argc, instr_pc, resume_pc) {
            Other::Done(outcome) => return outcome,
            Other::Call(id, argc) => (id, argc),
        },
    };
    if Some(id) == vm.intrinsics.generator.next
        && let Some(outcome) = super::iter::call_next(vm, host, window, argc, resume_pc)
    {
        return outcome;
    }
    let given = |index: usize| vm.regs.get(window + 1 + index).copied().unwrap_or_default();
    let (this, few) = (given(0), [given(1), given(2)]);
    if let Some(args) = few.get(..usize::from(argc))
        && let Some(native) = native_of(vm, id).filter(|native| !native.has_state)
    {
        let result = (native.func)(vm, host, this, args);
        if let Ok(value) = result {
            return CallOutcome::Value(value);
        }
        return retry_failed(vm, host, id, window, argc, instr_pc, result);
    }
    call_general(vm, host, id, window, argc, instr_pc)
}
/// Calls functions that carry state or belong to the host, and those that get a longer list of
/// arguments. It is a copy, because the function can change the registers.
#[inline(never)]
fn call_general(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    window: usize,
    argc: u8,
    instr_pc: u32,
) -> CallOutcome {
    let this = vm.regs.get(window + 1).copied().unwrap_or_default();
    let args = read_call_args(vm, window + 2, argc);
    let result = call_object(vm, host, callee, this, &args);
    if let Ok(value) = result {
        return CallOutcome::Value(value);
    }
    fail_result(vm, instr_pc, result)
}
/// A host object can be the receiver of a built-in that did not accept it. The registers still
/// hold what the call passed, so the calls that succeed need not keep it.
#[cold]
#[inline(never)]
fn retry_failed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    window: usize,
    argc: u8,
    instr_pc: u32,
    failed: Result<Value, JsError>,
) -> CallOutcome {
    let this = vm.regs.get(window + 1).copied().unwrap_or_default();
    let args = read_call_args(vm, window + 2, argc);
    let result = match native_of(vm, callee) {
        Some(native) => native.call_host(vm, host, this, &args, failed),
        None => failed,
    };
    fail_result(vm, instr_pc, result)
}
/// Takes the whole result, as an error of its own would need another place on the stack.
#[cold]
#[inline(never)]
fn fail_result(vm: &mut Vm, instr_pc: u32, result: Result<Value, JsError>) -> CallOutcome {
    match result {
        Ok(value) => CallOutcome::Value(value),
        Err(error) => fail_call(vm, instr_pc, error),
    }
}
/// Calls a function that is no closure.
#[inline(always)]
fn call_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    match native_of(vm, callee) {
        Some(native) => native.call(vm, host, callee, this, args),
        None => call_foreign(vm, host, callee, this, args),
    }
}
#[inline(never)]
fn call_foreign(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let header = vm.heap.header(callee);
    match header.kind {
        ObjectKind::NativeFn => refuse(ErrorKind::InternalError, ERR_NATIVE_MISSING),
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_call(vm, header.host_handle(), this, args)
        }
        ObjectKind::Proxy => crate::builtins::proxy::proxy_apply(vm, host, callee, this, args),
        _ => refuse(ErrorKind::TypeError, ERR_NOT_FUNCTION),
    }
}
/// Creates an error right where the caller has to return it.
#[cold]
#[inline(never)]
fn refuse(kind: ErrorKind, message: &str) -> Result<Value, JsError> {
    Err(JsError::new(kind, message))
}
/// Executes `Call` against the caller's overlapping window. Unlike the loop, not every caller
/// stores the result itself.
pub(crate) fn call_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> CallOutcome {
    let slot = vm.top_reg_base() + usize::from(a);
    let callee = vm.regs.get(slot).copied().unwrap_or_default();
    let outcome = call_known(vm, host, callee, a, argc, instr_pc, resume_pc);
    if let CallOutcome::Value(value) = outcome {
        set_reg(vm, slot, value);
    }
    outcome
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
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::SlowCall);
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
#[inline(never)]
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
#[inline(never)]
pub(crate) fn call_method_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    ic_index: usize,
    instr_pc: u32,
    resume_pc: u32,
) -> CallOutcome {
    let Some((site, frame)) = current_site(vm, a, argc, instr_pc, resume_pc) else {
        return CallOutcome::Unhandled;
    };
    let receiver_slot = site.caller_base + usize::from(a) + 1;
    let receiver = vm
        .regs
        .get(receiver_slot)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let receiver_id = receiver.as_object();
    if receiver_id.is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Host)
        && let Some(outcome) = host_method_call(vm, host, frame.chunk, ic_index, site, receiver)
    {
        return outcome;
    }
    let callee = match ic::get_prop_ic(vm, host, frame.chunk, ic_index, receiver, instr_pc) {
        OpResult::Value(value) => value,
        OpResult::Caught => return CallOutcome::Caught,
        OpResult::Unhandled => return CallOutcome::Unhandled,
    };
    set_reg(vm, site.caller_base + usize::from(a), callee);
    call_known(vm, host, callee, a, argc, instr_pc, resume_pc)
}
/// Pushes a Rust-invoked closure frame with `this` and arguments in registers.
pub(super) fn push_invoke_frame(
    vm: &mut Vm,
    callee: ObjectId,
    chunk: ChunkId,
    this: Value,
    args: &[Value],
) -> Result<(), JsError> {
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    }
    let flags = FRAME_IS_INVOKE | FRAME_IS_GUARDED;
    push_from_rust(vm, chunk, callee, flags, this, args)
}
/// Pushes the frame of a closure that needs nothing else, or reports why it cannot be called.
/// `false` leaves generators, async functions and most bound functions to `call_special`.
#[inline(never)]
fn push_callee(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<bool, JsError> {
    let Some(chunk) = closure_chunk(vm, callee) else {
        return Err(JsError::new(ErrorKind::InternalError, ERR_NO_CHUNK));
    };
    if body_of(vm, chunk)?.flags.0 & super::call_cold::BOUND_CHUNK_FLAG != 0 {
        return push_bound(vm, host, callee, args);
    }
    if vm.heap.header(callee).flags & FLAG_CTOR != 0 {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Class constructor cannot be invoked without 'new'",
        ));
    }
    let (strict, arrow, generator, is_async, _) = chunk_layout(vm, chunk)?;
    if generator || is_async {
        return Ok(false);
    }
    let this = coerce_sloppy_this(vm, host, this, strict, arrow)?;
    push_invoke_frame(vm, callee, chunk, this, args)?;
    Ok(true)
}
/// Pushes the frame of the function that a bound one stands for. The list of all arguments is
/// gone again before that function runs. One bound function around another takes the long way.
#[inline(never)]
fn push_bound(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    args: &[Value],
) -> Result<bool, JsError> {
    let Some(bound) = forward::bound_function(vm, callee) else {
        return Ok(false);
    };
    let unbound = |id: &ObjectId| {
        let header = vm.heap.header(*id);
        let flags = closure_flags(vm, header).filter(|_| header.kind == ObjectKind::Closure);
        flags.is_some_and(|flags| flags.0 & super::call_cold::BOUND_CHUNK_FLAG == 0)
    };
    let Some(target) = bound.target.as_object().filter(unbound) else {
        return Ok(false);
    };
    let mut all = bound.args;
    all.extend_from_slice(args);
    push_callee(vm, host, target, bound.this, &all)
}
/// Calls the closures that `push_callee` leaves alone. All of them do more than run a frame.
#[inline(never)]
fn call_special(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(chunk) = closure_chunk(vm, callee) else {
        return refuse(ErrorKind::InternalError, ERR_NO_CHUNK);
    };
    if body_of(vm, chunk)?.flags.0 & super::call_cold::BOUND_CHUNK_FLAG != 0 {
        return forward::invoke_bound(vm, host, callee, args);
    }
    let (strict, arrow, generator, _, _) = chunk_layout(vm, chunk)?;
    let this = coerce_sloppy_this(vm, host, this, strict, arrow)?;
    if generator {
        let argc = args.len().min(u16::MAX as usize) as u16;
        return super::iter::create_suspended_generator(vm, host, callee, this, args, argc, true);
    }
    super::iter::call_async_fn(vm, host, callee, this, args)
}
/// Calls `callee` for Rust. What prepares the call has returned before the function runs, because
/// this frame is there once for every level of a recursion through a getter or `valueOf`.
pub(crate) fn call_value_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    args: &[Value],
    weight: u32,
) -> Result<Value, JsError> {
    let Some(id) = callee.as_object() else {
        return refuse(ErrorKind::TypeError, ERR_NOT_FUNCTION);
    };
    let Some(guard) = super::NativeCallGuard::enter_weighted(vm, weight) else {
        return refuse(ErrorKind::RangeError, ERR_MAX_STACK);
    };
    let vm = &mut *guard.vm;
    if vm.heap.kind_of(id) != ObjectKind::Closure {
        return call_object(vm, host, id, this, args);
    }
    if push_callee(vm, host, id, this, args)? {
        return vm.run_to_completion(host);
    }
    call_special(vm, host, id, this, args)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::Atom;
    use crate::compiler::bytecode::{InlineCache, Opcode, encode_abc, encode_abx};
    use crate::host::HostHandle;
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
