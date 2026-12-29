// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! In-loop JS call/construct dispatch, native and host calls, and frame teardown.
pub(crate) use spread::copy_elements_to_regs;
use smallvec::SmallVec;
use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::compiler::bytecode::{
};
use crate::error::{ErrorKind, JsError};
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use super::frame::{
};
use super::{CallOutcome, OpResult, Vm, call_text, exception, ic, known_error, property};
const ERR_NATIVE_MISSING: &str = "native function is missing";
pub(crate) const ERR_MAX_STACK: &str = "Maximum call stack size exceeded";
const ERR_NO_CHUNK: &str = "closure has no chunk";
pub(super) fn body_of(vm: &mut Vm, chunk: ChunkId) -> Result<&ChunkBody, JsError> {
    vm.chunk_body(chunk)
}
/// Reads `prototype` through own inline slots without invoking accessors.
pub(crate) fn fast_prototype(
    vm: &Vm,
    callee: ObjectId,
    atom: crate::atom::Atom,
) -> Option<Option<ObjectId>> {
    let header = vm.heap.header(callee);
    if header.kind == ObjectKind::Proxy {
        return None;
    }
    if header.shape == ShapeId::DICT {
        if !super::prop_policy::dict_cache_allows(header.kind.as_u8()) {
            return None;
        }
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
}
pub(super) fn chunk_is_derived_ctor(vm: &Vm, chunk: ChunkId) -> bool {
        .is_some_and(|flags| flags.has(ChunkFlags::DERIVED_CTOR))
}
pub(super) fn is_default_derived_ctor(vm: &mut Vm, callee: ObjectId, chunk: ChunkId) -> bool {
    let marked = vm.heap.header(callee).aux_u32 == 1;
    marked
        && body_of(vm, chunk).is_ok_and(|body| {
            body.flags.has(ChunkFlags::DERIVED_CTOR)
                && body.code.len() == 2
                && decode_op(body.code[0]) == Opcode::LoadPrim
                && decode_op(body.code[1]) == Opcode::Return
                && body.param_count == 0
                && body.consts.is_empty()
                && body.upvalues.is_empty()
        })
}
fn closure_chunk(vm: &Vm, closure: ObjectId) -> Option<ChunkId> {
}
fn chunk_layout(vm: &mut Vm, chunk: ChunkId) -> Result<(bool, bool, bool, bool, bool), JsError> {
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
pub(crate) use forward::{
    apply_arguments, bound_function, is_bound_value, resolve_bound_new_target, unwind_bound_chain,
};
pub(crate) use native::{mark_shortcuts, native_getter_magic, raise_regexp_error, run_fast_getter};
pub(crate) use super::call_cold::{
    construct_value, create_class, pop_frame_after_panic, pop_frame_for_unwind, return_value,
};
pub(crate) fn pop_frame_cleanup(vm: &mut Vm, frame: CallFrame) {
    exception::pop_cold_frame(
        vm,
        vm.frames.len().saturating_sub(1),
        frame.has_cold(),
    );
    vm.frames.pop();
    vm.check_runnable()?;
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
}
pub(super) fn is_host_callable(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Host && header.flags & FLAG_CALLABLE != 0
}
#[derive(Clone, Copy)]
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
    if construct {
        match super::call_cold::closure_is_constructor(vm, callee) {
            Ok(true) => {}
            Ok(false) => return fail_constructor(vm, instr_pc, Value::from_object(callee)),
            Err(error) => return fail_call(vm, instr_pc, error),
        }
    } else if header.flags & FLAG_CTOR != 0 {
        let error = call_text::class_without_new(vm, callee, chunk);
        return fail_call(vm, instr_pc, error);
    }
    if generator || is_async {
        if construct {
            return fail_constructor(vm, instr_pc, Value::from_object(callee));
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
        match super_call::push_inherited(vm, callee, site) {
            SuperPush::OutOfFuel => {
                let error = vm.exhaust_fuel();
                return fail_call(vm, instr_pc, error);
            }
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
            Err(error) => return fail_call(vm, instr_pc, error),
        }
        let proto = match property::get_property(vm, host, Value::from_object(callee), proto_atom) {
            Ok(value) => value.as_object().or(vm.intrinsics.object_proto),
            Err(error) => return fail_call(vm, instr_pc, error),
        };
        ret_dst: u16::from(a),
        flags,
    CallOutcome::Pushed
}
#[cold]
#[inline(never)]
    match exception::raise_error(vm, instr_pc, error) {
        OpResult::Caught => CallOutcome::Caught,
        _ => CallOutcome::Unhandled,
    }
}
#[cold]
#[inline(never)]
fn fail_kind(vm: &mut Vm, instr_pc: u32, kind: ErrorKind, message: &str) -> CallOutcome {
    fail_call(vm, instr_pc, JsError::new(kind, message))
}
#[cold]
#[inline(never)]
    let error = match iterated_value(vm, instr_pc) {
        Some(value) => known_error::not_iterable(vm, instr_pc, value),
        None => call_text::not_a_function(vm, instr_pc, callee),
    };
    fail_call(vm, instr_pc, error)
}
/// The receiver of the call at `instr_pc` when that is the call that creates an iterator.
#[cold]
#[inline(never)]
fn iterated_value(vm: &mut Vm, instr_pc: u32) -> Option<Value> {
    let frame = vm.frames.last().copied()?;
    let creates = decode_op(word) == Opcode::Call && decode_c(word) == CALL_ITERATOR_METHOD;
    creates.then(|| vm.regs.get(receiver).copied())?
}
fn fail_constructor(vm: &mut Vm, instr_pc: u32, callee: Value) -> CallOutcome {
    let error = call_text::not_a_constructor(vm, instr_pc, callee);
    fail_call(vm, instr_pc, error)
}
/// Stores where the running frame continues, so that a stack trace can find its line.
pub(super) fn store_pc(vm: &mut Vm, resume_pc: u32) {
    if let Some(frame) = vm.frames.last_mut() {
    }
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
    let end = (start + usize::from(argc)).min(vm.regs.len());
    let mut args = SmallVec::new();
    if let Some(slice) = vm.regs.get(start..end) {
        for &value in slice {
            args.push(value);
        }
    }
    args
}
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    }
}
pub(crate) fn call_known(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
}
    if vm.is_terminated() {
        return Ran::Unhandled;
    }
pub(crate) fn call_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
    let callee = vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED);
}
/// Executes `Construct` with `[callee, args..]` in the caller's window.
pub(crate) fn construct_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
    let Some((site, _)) = current_site(vm, a, argc, instr_pc, resume_pc) else {
    };
    let Some(callee_id) = callee.as_object() else {
    };
    if vm.is_terminated() {
        return Ran::Unhandled;
    }
        if let Some(len) = len
            && let Ok(value) =
                crate::builtins::array_with_len_proto(vm, len, vm.intrinsics.array_proto)
        {
    let header = vm.heap.header(callee_id);
    if header.kind == ObjectKind::Closure {
    }
    store_pc(vm, resume_pc);
    let args = read_call_args(vm, site.caller_base + usize::from(a) + 1, argc);
    let result = match header.kind {
        ObjectKind::NativeFn => {
            if header.flags & FLAG_CTOR == 0 || header.flags & FLAG_NON_CONSTRUCTIBLE != 0 {
            }
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
            };
            native.invoke(vm, host, callee, &args)
        }
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_construct(vm, header.host_handle(), callee, &args)
        }
        ObjectKind::Proxy => {
            crate::builtins::proxy::proxy_construct(vm, host, callee_id, &args, callee)
        }
    };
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
    store_pc(vm, site.resume_pc);
    let args = read_call_args(vm, caller_base + usize::from(a) + 2, argc);
    let result = host.host_call_method(vm, header.host_handle(), receiver, key, &args)?;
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
    let Some((site, frame)) = current_site(vm, a, argc, instr_pc, resume_pc) else {
    };
    let receiver = vm
        .regs
        .get(receiver_slot)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    }
        OpResult::Value(value) => value,
    };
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
    if body_of(vm, chunk)?.flags.0 & super::call_cold::BOUND_CHUNK_FLAG != 0 {
        return forward::invoke_bound(vm, host, callee, args);
    }
    if vm.heap.header(callee).flags & FLAG_CTOR != 0 {
        return Err(call_text::class_without_new(vm, callee, chunk));
    }
    if args.len() > usize::from(u16::MAX) {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    }
    let this = coerce_sloppy_this(vm, host, this, strict, arrow)?;
    if generator {
        let argc = args.len() as u16;
        return super::iter::create_suspended_generator(vm, host, callee, this, args, argc, true);
    }
    if is_async {
    }
    vm.run_to_completion_guarded(host)
}
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    args: &[Value],
    weight: u32,
) -> Result<Value, JsError> {
    let Some(id) = callee.as_object() else {
        return Err(call_text::value_not_a_function(vm, callee));
    };
    let Some(guard) = super::NativeCallGuard::enter_weighted(vm, weight) else {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    };
    let vm = &mut *guard.vm;
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Closure => invoke_closure_frame(vm, host, id, this, args),
        _ => call_non_closure(vm, host, id, header, callee, this, args),
    }
}

#[inline(never)]
fn call_non_closure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: crate::value::ObjectId,
    header: ObjHeader,
    callee: Value,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    match header.kind {
        ObjectKind::NativeFn => {
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
                return Err(JsError::new(ErrorKind::InternalError, ERR_NATIVE_MISSING));
            };
        }
        ObjectKind::Host if is_host_callable(&header) => {
        }
        _ => Err(call_text::value_not_a_function(vm, callee)),
    }
}
#[cfg(test)]
