// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! In-loop JS call/construct dispatch, native and host calls, and frame teardown.
mod accessor;
mod cache;
mod callback;
mod enter;
mod forward;
mod leave;
mod native;
mod rounds;
mod start;
pub(crate) mod instance;
mod super_call;
mod trap;
pub(crate) use cache::CallCache;
use smallvec::SmallVec;
use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::compiler::bytecode::{
    CALL_ITERATOR_METHOD, Chunk, ChunkBody, ChunkFlags, Entry, Opcode, decode_a, decode_c,
    decode_op,
};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, FLAG_CTOR, ObjectKind, ObjHeader};
use crate::host::{HostHooks, MethodCall};
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use super::frame::{
    CallFrame, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY, FRAME_IS_GUARDED, FRAME_IS_INVOKE,
    FRAME_IS_SAMPLED, MAX_CALL_DEPTH,
};
use super::indexed_ops::Ran;
use super::{CallOutcome, OpResult, Vm, call_text, exception, ic, known_error, property};
use native::Native;
use start::{find, push};
const ERR_NATIVE_MISSING: &str = "native function is missing";
pub(crate) const ERR_MAX_STACK: &str = "Maximum call stack size exceeded";
const ERR_NO_CHUNK: &str = "closure has no chunk";
const ERR_NO_END: &str = "instruction pointer out of bounds";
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
    vm.chunks.get(chunk)?.flags()
}
pub(super) fn chunk_is_derived_ctor(vm: &Vm, chunk: ChunkId) -> bool {
    vm.chunks
        .get(chunk)
        .and_then(Chunk::flags)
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
pub(crate) use accessor::{
    call_getter, enter_field_init, enter_field_init_resume, enter_getter, enter_private,
    enter_prop_get_fast, enter_prop_set_fast, enter_setter,
};
pub(crate) use callback::{
    Callback, InvokeReturn, call_reaction_handler, finish_invoked, sort_in_loop, with_callback,
    with_microtask_drain,
};
pub(crate) use enter::{push_call, push_closure_fast};
pub(crate) use forward::{apply_arguments, bound_function, is_bound_value, unwind_bound_chain};
pub(crate) use leave::{FastReturn, fast_return};
pub(crate) use native::{fast_getter_kind, mark_shortcuts, run_fast_getter};
pub(crate) use rounds::finish_round;
pub(crate) use start::{
    Place, Target, closure_payload, push_frame, push_generator, push_suspended, restart_frame,
};
pub(crate) use super_call::{SuperPush, push_class_ext_resume, push_construct_fast};
pub(crate) use trap::{
    drop_note, enter_get, enter_get_direct, enter_get_element, enter_has, enter_set,
    enter_set_element, finish_trap,
};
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
    if frame.has_flag(super::frame::FRAME_HAS_PARKED)
        || vm
            .parked_gen
            .is_running_at(vm.frames.len().saturating_sub(1))
    {
        super::iter::spill_parked(vm);
    }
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
    if vm.parked_gen.is_some() {
        super::iter::spill_parked(vm);
    }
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
pub(crate) struct CallSite {
    pub(crate) caller_base: usize,
    pub(crate) a: u8,
    pub(crate) argc: u8,
    pub(crate) instr_pc: u32,
    pub(crate) resume_pc: u32,
}
impl CallSite {
    /// The register of the callee. The receiver and the arguments come after it.
    #[inline(always)]
    pub(super) fn window(self) -> usize {
        self.caller_base + usize::from(self.a)
    }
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
            return fail_constructor(vm, instr_pc, Value::from_object(callee));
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
    if construct && is_default_derived_ctor(vm, callee, chunk) {
        match super_call::push_inherited(vm, callee, site) {
            SuperPush::Pushed => return CallOutcome::Pushed,
            SuperPush::Fallback => {}
            SuperPush::OutOfFuel => return fail_call(vm, instr_pc, exception::fuel_error()),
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
    let wide = vm.frames.last().is_some_and(CallFrame::is_wide);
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
#[cold]
#[inline(never)]
pub(super) fn fail_call(vm: &mut Vm, instr_pc: u32, error: JsError) -> CallOutcome {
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
pub(super) fn fail_callee(vm: &mut Vm, instr_pc: u32, callee: Value) -> CallOutcome {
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
    let word = *body_of(vm, frame.chunk).ok()?.code.get(instr_pc as usize)?;
    let creates = decode_op(word) == Opcode::Call && decode_c(word) == CALL_ITERATOR_METHOD;
    let receiver = frame.reg_base as usize + usize::from(decode_a(word)) + 1;
    creates.then(|| vm.regs.get(receiver).copied())?
}
fn fail_constructor(vm: &mut Vm, instr_pc: u32, callee: Value) -> CallOutcome {
    let error = call_text::not_a_constructor(vm, instr_pc, callee);
    fail_call(vm, instr_pc, error)
}
/// Stores where the running frame continues, so that a stack trace can find its line.
pub(super) fn store_pc(vm: &mut Vm, resume_pc: u32) {
    if let Some(frame) = vm.frames.last_mut() {
        frame.pc = resume_pc;
    }
}
fn set_reg(vm: &mut Vm, slot: usize, value: Value) {
    if slot < vm.regs.len() {
        vm.regs[slot] = value;
    }
}
#[inline(always)]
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
pub(super) fn read_call_args(vm: &Vm, start: usize, argc: u8) -> SmallVec<[Value; 8]> {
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
pub(super) fn settle_code(vm: &mut Vm, slot: usize, outcome: CallOutcome) -> u32 {
    match outcome {
        CallOutcome::Value(value) => {
            set_reg(vm, slot, value);
            0
        }
        CallOutcome::Pushed | CallOutcome::Caught => 1,
        CallOutcome::Unhandled => 2,
    }
}

/// Calls everything that is not simply a built-in, and reports what cannot be called at all.
/// Methods that the inline cache did not know come here too.
#[inline(never)]
fn call_other(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    caller_base: usize,
    a_argc: u32,
    instr_pc: u32,
    resume_pc: u32,
) -> u32 {
    let called = Value::from_object(callee);
    let mut site = CallSite {
        caller_base,
        a: a_argc as u8,
        argc: (a_argc >> 8) as u8,
        instr_pc,
        resume_pc,
    };
    let mut callee = callee;
    // `apply` can be given itself and its own arguments, so this stops early and leaves the rest to
    // the native functions. Forwarding runs first because plain closures tried the fast path.
    for _ in 0..8 {
        let Some((target, next_site)) = forward::forwarded(vm, callee, site) else {
            break;
        };
        site = next_site;
        match target {
            forward::Target::Closure { id, index, chunk } => {
                if enter::push_known(vm, MAX_CALL_DEPTH, id, index, chunk, site).is_some() {
                    return 1;
                }
                let outcome = push_js_frame(vm, host, id, site, false);
                return settle_code(vm, site.window(), outcome);
            }
            forward::Target::Native(native) if !native.forwards() => {
                return 3 | (u32::from(site.argc) << 8);
            }
            forward::Target::Native(native) => callee = native.callee(),
            forward::Target::Other(id) => callee = id,
        }
    }
    if Native::find(vm, callee).is_some() {
        return 3 | (u32::from(site.argc) << 8);
    }
    if enter::push_call(vm, MAX_CALL_DEPTH, callee, site).is_some() {
        return 1;
    }
    let header = vm.heap.header(callee);
    if header.kind == ObjectKind::Closure {
        // A call that only left the loop to look at the heap is not a slow one.
        #[cfg(test)]
        if called.as_object() == Some(callee) {
            crate::counters::count(crate::counters::Event::SlowCall);
        }
        let outcome = push_js_frame(vm, host, callee, site, false);
        return settle_code(vm, site.window(), outcome);
    }
    super::call_cold::call_unusual(vm, host, callee, called, site)
}

/// Puts the result of a call where its callee was. All calls of the loop want it there, and what
/// is left to tell then fits in a machine register.
#[inline(always)]
fn settle(vm: &mut Vm, slot: usize, outcome: CallOutcome) -> Ran {
    match outcome {
        CallOutcome::Value(value) => {
            set_reg(vm, slot, value);
            Ran::Done
        }
        CallOutcome::Pushed | CallOutcome::Caught => Ran::Caught,
        CallOutcome::Unhandled => Ran::Unhandled,
    }
}

#[cold]
#[inline(never)]
fn fail_callee_ran(vm: &mut Vm, instr_pc: u32, callee: Value) -> Ran {
    match fail_callee(vm, instr_pc, callee) {
        CallOutcome::Caught | CallOutcome::Pushed => Ran::Caught,
        _ => Ran::Unhandled,
    }
}

/// Calls whatever `callee` is, with the arguments in the caller's window. Built-ins come first,
/// as the loop has already called every function that only needs a frame.
#[inline(never)]
pub(crate) fn call_known(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> Ran {
    let Some(caller) = vm.frames.last() else {
        return Ran::Unhandled;
    };
    let caller_base = caller.reg_base as usize;
    let slot = caller_base + usize::from(a);
    let Some(callee_id) = callee.as_object() else {
        return fail_callee_ran(vm, instr_pc, callee);
    };
    vm.safe_point(host);
    if Some(callee_id) == vm.intrinsics.function_call
        && argc >= 3
        && enter::push_call_more(vm, MAX_CALL_DEPTH, caller_base, a, argc, resume_pc)
    {
        return Ran::Caught;
    }
    let (native, argc) = match forward::direct_native(vm, callee_id, slot, argc) {
        Some(pair) => pair,
        None => {
            if super::iter::try_call_generator(vm, callee_id, slot, argc) {
                return Ran::Done;
            }
            let a_argc = u32::from(a) | (u32::from(argc) << 8);
            let (cid, cb) = (callee_id, caller_base);
            let r = call_other(vm, host, cid, cb, a_argc, instr_pc, resume_pc);
            if r <= 2 {
                return match r {
                    0 => Ran::Done,
                    1 => Ran::Caught,
                    _ => Ran::Unhandled,
                };
            }
            let Some(id) = vm.regs[slot].as_object() else {
                return Ran::Unhandled;
            };
            let Some(native) = Native::find(vm, id) else {
                return Ran::Unhandled;
            };
            (native, (r >> 8) as u8)
        }
    };
    native::call(vm, host, native, caller_base, a, argc, instr_pc, resume_pc)
}

/// Executes `Call` against the caller's overlapping window, for callers that have not read the
/// callee yet.
pub(crate) fn call_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> Ran {
    let slot = vm.top_reg_base() + usize::from(a);
    let callee = vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED);
    call_known(vm, host, callee, a, argc, instr_pc, resume_pc)
}
/// Executes `Construct` with `[callee, args..]` in the caller's window.
#[inline(never)]
pub(crate) fn construct_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> Ran {
    let slot = vm.top_reg_base() + usize::from(a);
    let outcome = construct_any(vm, host, a, argc, instr_pc, resume_pc);
    settle(vm, slot, outcome)
}
#[inline(always)]
fn construct_any(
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
        return fail_constructor(vm, instr_pc, callee);
    };
    vm.safe_point(host);
    // Direct `new Array(n)` cannot throw for non-negative i32 lengths and uses the fixed
    // Array.prototype, so skip SmallVec arg copying and native dispatch.
    if Some(callee_id) == vm.intrinsics.array_ctor && argc <= 1 {
        let len = if argc == 0 {
            Some(0u32)
        } else {
            vm.regs
                .get(callee_slot + 1)
                .and_then(|v| v.as_i32())
                .and_then(|n| u32::try_from(n).ok())
        };
        if let Some(len) = len {
            let value = crate::builtins::array_with_len_proto(vm, len, vm.intrinsics.array_proto);
            return CallOutcome::Value(value);
        }
    }
    if super_call::push_construct(vm, MAX_CALL_DEPTH, callee_id, site).is_some() {
        return CallOutcome::Pushed;
    }
    let header = vm.heap.header(callee_id);
    if header.kind == ObjectKind::Closure {
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::SlowCall);
        return push_js_frame(vm, host, callee_id, site, true);
    }
    store_pc(vm, resume_pc);
    let args = read_call_args(vm, site.caller_base + usize::from(a) + 1, argc);
    let result = match header.kind {
        ObjectKind::NativeFn => {
            if header.flags & FLAG_CTOR == 0 || header.flags & FLAG_NON_CONSTRUCTIBLE != 0 {
                return fail_constructor(vm, instr_pc, callee);
            }
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
                return fail_kind(vm, instr_pc, ErrorKind::InternalError, ERR_NATIVE_MISSING);
            };
            native.invoke(vm, host, callee, &args)
        }
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_construct(vm, header.host_handle(), callee, &args)
        }
        ObjectKind::Proxy => {
            crate::builtins::proxy::proxy_construct(vm, host, callee_id, &args, callee)
        }
        _ => return fail_constructor(vm, instr_pc, callee),
    };
    match result {
        Ok(value) => CallOutcome::Value(value),
        Err(error) => fail_call(vm, instr_pc, error),
    }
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
        .filter(|cache| cache.private_place().is_none())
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
    Some(match result {
        Ok(MethodCall::Returned(value)) => CallOutcome::Value(value),
        Ok(MethodCall::NotCallable(callee)) => fail_callee(vm, instr_pc, callee),
        Err(error) => fail_call(vm, instr_pc, error),
    })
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
) -> Ran {
    let Some((site, frame)) = current_site(vm, a, argc, instr_pc, resume_pc) else {
        return Ran::Unhandled;
    };
    let slot = site.caller_base + usize::from(a);
    let receiver_slot = slot + 1;
    let receiver = vm
        .regs
        .get(receiver_slot)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    if let Some(outcome) = host_method_call(vm, host, frame.chunk, ic_index, site, receiver) {
        return settle(vm, slot, outcome);
    }
    let callee = match ic::get_prop_ic(vm, host, frame.chunk, ic_index, receiver, instr_pc) {
        OpResult::Value(value) => value,
        OpResult::Caught => return Ran::Caught,
        OpResult::Unhandled => return Ran::Unhandled,
    };
    set_reg(vm, slot, callee);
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
    let (strict, arrow, generator, is_async, _) = chunk_layout(vm, chunk)?;
    let this = coerce_sloppy_this(vm, host, this, strict, arrow)?;
    if generator {
        let argc = args.len().min(u16::MAX as usize) as u16;
        return super::iter::create_suspended_generator(vm, host, callee, this, args, argc, true);
    }
    if is_async {
        return super::iter::call_async_fn(vm, host, callee, this, args);
    }
    push_invoke_frame(vm, callee, chunk, this, args)?;
    vm.run_to_completion(host)
}
pub(crate) fn call_value_inner(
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
        ObjectKind::NativeFn => {
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
                return Err(JsError::new(ErrorKind::InternalError, ERR_NATIVE_MISSING));
            };
            native.call(vm, host, id, this, args)
        }
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_call(vm, header.host_handle(), this, args)
        }
        ObjectKind::Proxy => crate::builtins::proxy::proxy_apply(vm, host, id, this, args),
        _ => Err(call_text::value_not_a_function(vm, callee)),
    }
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
        ) -> Option<Result<MethodCall, JsError>> {
            self.method_calls += 1;
            self.last = Some((key, h, recv, args.first().and_then(|value| value.as_i32())));
            if self.disabled {
                return None;
            }
            let value = args.first().and_then(|value| value.as_i32()).unwrap_or(0);
            Some(Ok(MethodCall::Returned(Value::from_i32(value + 100))))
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
    fn a_host_property_that_is_no_function_is_named_in_the_error() {
        struct MissingMethod;
        impl HostHooks<Vm> for MissingMethod {
            fn host_call_method(
                &mut self,
                _vm: &mut Vm,
                _h: HostHandle,
                _recv: Value,
                _key: Atom,
                _args: &[Value],
            ) -> Option<Result<MethodCall, JsError>> {
                Some(Ok(MethodCall::NotCallable(Value::UNDEFINED)))
            }
        }
        let mut realm = crate::realm::Realm::new().expect("realm");
        let list = realm.vm.alloc_host_object(HostHandle::new(5), false);
        realm.vm.root_temp(list);
        let atom = realm.vm.intern("list");
        realm.vm.declare_global(atom, list, true);
        let error = realm
            .eval_value("list.add(1)", &mut MissingMethod)
            .expect_err("not a function");
        assert_eq!(error.message, "list.add is not a function");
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
