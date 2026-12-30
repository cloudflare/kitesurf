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
mod known;
mod spread;
mod super_call;
mod trap;
pub(crate) use cache::{CallCache, MethodSlotState, PairPtr};
pub(crate) use spread::copy_elements_to_regs;
use smallvec::SmallVec;
use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::compiler::bytecode::{
    CALL_ITERATOR_METHOD, ChunkBody, ChunkFlags, Entry, Opcode, decode_a, decode_c, decode_op,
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
use super::packed::Packed;
use super::{CallOutcome, OpResult, Vm, call_text, exception, ic, known_error, property};
use native::Native;
pub(super) use native::{
    SHORTCUT_DIRECT, SHORTCUT_FN_CALL, SHORTCUT_FN_CALL_NATIVE, SHORTCUT_MAP, is_string_replace,
};
pub(super) use native::shortcut_id_of as native_shortcut_id;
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
    let chunk = crate::vm::upvalue::closure_chunk(header)?;
    vm.chunk_flags(chunk)
}
pub(super) fn chunk_is_derived_ctor(vm: &Vm, chunk: ChunkId) -> bool {
    vm.chunk_flags(chunk)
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
                && body.atoms().is_empty()
                && body.ic_count() == 0
                && body.upvalues.is_empty()
                && body.handlers().is_empty()
                && body.child_chunks().is_empty()
        })
}
fn closure_chunk(vm: &Vm, closure: ObjectId) -> Option<ChunkId> {
    crate::vm::upvalue::closure_chunk(vm.heap.header(closure))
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
    call_getter, enter_field_init, enter_getter, enter_private, enter_prop_get_fast,
    enter_prop_set_fast, enter_setter,
};
pub(crate) use callback::{
    ActiveReplace, Callback, InvokeReturn, call_reaction_handler, call_reaction_handler_slot,
    collect_js_iterator, finish_invoked, replace_in_loop, sort_in_loop, trivial_sub_comparator,
    with_callback_dyn, with_microtask_drain,
};
pub(crate) use enter::{
    FastCall, ProtoMethodCall, push_call, push_closure_fast, push_fn_call_fast,
    push_proto_method_fast,
};
pub(crate) use forward::{
    apply_arguments, bound_function, is_bound_value, resolve_bound_new_target, unwind_bound_chain,
};
pub(crate) use leave::{FastReturn, IterReturn, fast_return, finish_method_call, return_iter_result};
pub(crate) use native::{mark_shortcuts, native_getter_magic, raise_regexp_error, run_fast_getter};
pub(crate) use rounds::finish_round;
pub(crate) use spread::push_apply_arguments_fast;
pub(crate) use start::{
    Place, Target, closure_parts, closure_payload, find_plain, pop_top_frame_fast,
    push_async_generator_end, push_async_inline, push_frame, push_generator, push_generator_end,
    push_suspended, push_yield_star_inline, restart_frame,
};
pub(crate) use super_call::{SuperPush, push_class_ext_resume, push_construct_fast, pushes_ext_frame};
pub(super) use super_call::construct_native_with_shim;
pub(crate) use trap::{
    call_plain_trap, drop_note, enter_get, enter_get_direct, enter_get_element, enter_has,
    enter_set, enter_set_element, fast_proxy_delete, fast_proxy_get, fast_proxy_has,
    fast_proxy_set, finish_trap,
};
pub(crate) use super::call_cold::{
    construct_value, create_class, pop_frame_after_panic, pop_frame_for_unwind, return_value,
};
pub(crate) fn pop_frame_cleanup(vm: &mut Vm, frame: CallFrame) {
    exception::pop_cold_frame(
        vm,
        vm.frames.len().saturating_sub(1),
        frame.has_cold(),
        frame.cold_idx(),
    );
    if frame.has_flag(super::frame::FRAME_HAS_PARKED)
        || vm
            .parked_gen
            .is_running_at(vm.frames.len().saturating_sub(1))
    {
        super::iter::spill_parked(vm);
    }
    vm.frames.pop();
    if frame.clears_on_return() {
        vm.drop_unused_registers();
        let start = frame.reg_base() as usize;
        let end = (frame.reg_end() as usize).min(vm.regs.len());
        if start < end {
            vm.regs[start..end].fill(Value::UNDEFINED);
        }
    }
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
    vm.check_runnable()?;
    if vm.parked_gen.is_some() {
        super::iter::spill_parked(vm);
    }
    let h = vm.heap.header(closure);
    let Some(target) = find(vm, closure, h.payload as u32, chunk, h.flags, Entry::RUNS) else {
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
    if construct {
        match super::call_cold::closure_is_constructor(vm, callee) {
            Ok(true) => {}
            Ok(false) => return fail_constructor(vm, instr_pc, Value::from_object(callee)),
            Err(error) => return fail_call(vm, instr_pc, error),
        }
        if header.flags & crate::builtins::function::FLAG_BOUND != 0 {
            return super_call::construct_bound_slow(vm, host, callee, site);
        }
    } else if header.flags & crate::builtins::function::FLAG_BOUND != 0 {
        store_pc(vm, resume_pc);
        let args = read_call_args(vm, caller_base + usize::from(a) + 2, argc);
        return match forward::invoke_bound(vm, host, callee, &args) {
            Ok(value) => {
                set_reg(vm, caller_base + usize::from(a), value);
                CallOutcome::Value(value)
            }
            Err(error) => fail_call(vm, instr_pc, error),
        };
    } else if header.flags & FLAG_CTOR != 0 {
        let error = call_text::class_without_new(vm, callee, chunk);
        return fail_call(vm, instr_pc, error);
    }
    let (strict, arrow, generator, is_async, derived) = match chunk_layout(vm, chunk) {
        Ok(layout) => layout,
        Err(error) => return fail_call(vm, instr_pc, error),
    };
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
    caller_frame.set_pc(resume_pc);
    if construct && is_default_derived_ctor(vm, callee, chunk) {
        match super_call::push_inherited(vm, callee, site) {
            SuperPush::Pushed => return CallOutcome::Pushed,
            SuperPush::Fallback => {}
            SuperPush::OutOfFuel => {
                let error = vm.exhaust_fuel();
                return fail_call(vm, instr_pc, error);
            }
        }
        let args = read_call_args(vm, caller_base + usize::from(a) + 1, argc);
        let new_target = Value::from_object(callee);
        if let Some(parent_id) = vm.heap.proto_of(callee)
            && let Some(outcome) =
                super_call::construct_native_with_shim(vm, host, parent_id, &args, new_target, 1)
        {
            return match outcome {
                Ok(value) => {
                    set_reg(vm, caller_base + usize::from(a), value);
                    CallOutcome::Value(value)
                }
                Err(error) => fail_call(vm, instr_pc, error),
            };
        }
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
        let proto = match property::get_property(vm, host, Value::from_object(callee), proto_atom) {
            Ok(value) => value.as_object().or(vm.intrinsics.object_proto),
            Err(error) => return fail_call(vm, instr_pc, error),
        };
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
    let word = *body_of(vm, frame.chunk())
        .ok()?
        .code
        .get(instr_pc as usize)?;
    let creates = decode_op(word) == Opcode::Call && decode_c(word) == CALL_ITERATOR_METHOD;
    let receiver = frame.reg_base() as usize + usize::from(decode_a(word)) + 1;
    creates.then(|| vm.regs.get(receiver).copied())?
}
fn fail_constructor(vm: &mut Vm, instr_pc: u32, callee: Value) -> CallOutcome {
    let error = call_text::not_a_constructor(vm, instr_pc, callee);
    fail_call(vm, instr_pc, error)
}
/// Stores where the running frame continues, so that a stack trace can find its line.
pub(super) fn store_pc(vm: &mut Vm, resume_pc: u32) {
    if let Some(frame) = vm.frames.last_mut() {
        frame.set_pc(resume_pc);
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
    let caller_base = frame.reg_base() as usize;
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
            #[rustfmt::skip]
            forward::Target::Closure { id, index, chunk, marks } => {
                if enter::push_known(vm, MAX_CALL_DEPTH, id, index, chunk, marks, site).is_some() {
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

#[inline(always)]
fn settle_outcome(outcome: CallOutcome, vm: &mut Vm, slot: usize) -> Ran {
    settle(vm, slot, outcome)
}
#[cold]
#[inline(never)]
fn fail_callee_ran(vm: &mut Vm, instr_pc: u32, callee: Value) -> Ran {
    match fail_callee(vm, instr_pc, callee) {
        CallOutcome::Caught | CallOutcome::Pushed => Ran::Caught,
        _ => Ran::Unhandled,
    }
}

/// Packs call register, argument count, instruction delta and resume PC into one register.
/// Keeps `call_known_slot` at four Wasm parameters so none spill onto the machine stack.
#[inline(always)]
pub(crate) const fn pack_call_site(a: u8, argc: u8, instr_pc: u32, resume_pc: u32) -> u64 {
    let delta = resume_pc.wrapping_sub(instr_pc) & 0xFF;
    (a as u64) | ((argc as u64) << 8) | ((delta as u64) << 16) | ((resume_pc as u64) << 32)
}

/// Packs a one-word `Call` or `CallMethodIc` site without recomputing `instr_pc` in `run_u32`.
/// Both opcodes are one word long, so `instr_pc` is always `resume_pc.wrapping_sub(1)`.
#[inline(always)]
pub(crate) const fn pack_call_one(a: u8, argc: u8, resume_pc: u32) -> u64 {
    (a as u64) | ((argc as u64) << 8) | (1u64 << 16) | ((resume_pc as u64) << 32)
}

/// Calls whatever `callee` is, with the arguments in the caller's window.
/// Routes active static-slot VMs through shortcut dispatch and nested VMs to the slow path.
#[inline(always)]
pub(crate) fn call_known(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site_bits: u64,
) -> Ran {
    if core::ptr::eq(vm, super::slot::addr()) {
        known::call_known_via_slot(vm, host, callee, site_bits)
    } else {
        call_known_slow(vm, host, callee, site_bits)
    }
}

#[inline(always)]
pub(super) fn call_leaf_hint(vm: &Vm, window: u32, argc_sc: u32) -> Value {
    if core::ptr::eq(vm, super::slot::addr()) {
        call_leaf_slot(vm, window, argc_sc)
    } else {
        Value::EMPTY
    }
}

#[inline(never)]
pub(super) fn call_leaf_slot(vm: &Vm, window: u32, argc_sc: u32) -> Value {
    native::run_leaf(vm, window, argc_sc)
}

#[inline(always)]
pub(super) fn call_map_hint(vm: &mut Vm, window: u32, argc_sc: u32) -> Value {
    if core::ptr::eq(vm, super::slot::addr()) {
        call_map_slot(vm, window, argc_sc)
    } else {
        Value::EMPTY
    }
}

#[inline(never)]
pub(super) fn call_map_slot(vm: &mut Vm, window: u32, argc_sc: u32) -> Value {
    native::run_map(vm, window, argc_sc)
}

#[inline(always)]
pub(super) fn call_known_hint(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site_bits: u64,
    win_sc: u64,
) -> Packed {
    if core::ptr::eq(vm, super::slot::addr()) {
        call_known_slot(vm, host, callee, site_bits, win_sc)
    } else {
        known::call_known_hint_slow(vm, host, callee, site_bits)
    }
}

#[inline(never)]
fn call_known_slot(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site_bits: u64,
    win_sc: u64,
) -> Packed {
    match native::run_hot(vm, host, callee, site_bits, win_sc) {
        native::HotOutcome::Done(packed) => packed,
        native::HotOutcome::Fallback => known::call_known_fallback(vm, host, callee, site_bits),
        native::HotOutcome::Rest => native::run_rest(vm, host, callee, site_bits, win_sc),
    }
}

/// Cold fallback when a second nested VM runs outside the static slot.
/// Skips shortcuts so none of the shortcut helpers acquire a second caller.
#[cold]
#[inline(never)]
#[optimize(size)]
fn call_known_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site_bits: u64,
) -> Ran {
    let a = site_bits as u8;
    let argc = (site_bits >> 8) as u8;
    let resume_pc = (site_bits >> 32) as u32;
    let instr_pc = resume_pc.wrapping_sub(u32::from((site_bits >> 16) as u8));
    let Some(caller) = vm.frames.last() else {
        return Ran::Unhandled;
    };
    let caller_base = caller.reg_base() as usize;
    let slot = caller_base + usize::from(a);
    let Some(callee_id) = callee.as_object() else {
        return fail_callee_ran(vm, instr_pc, callee);
    };
    vm.safe_point(host);
    if vm.is_terminated() {
        return Ran::Unhandled;
    }
    if let Some(native) = Native::find(vm, callee_id)
        && !native.forwards()
    {
        return native::call_slow(vm, host, native, a, argc, instr_pc, resume_pc);
    }
    let a_argc = u32::from(a) | (u32::from(argc) << 8);
    let r = call_other(
        vm,
        host,
        callee_id,
        caller_base,
        a_argc,
        instr_pc,
        resume_pc,
    );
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
    native::call_slow(vm, host, native, a, (r >> 8) as u8, instr_pc, resume_pc)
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
    call_known(
        vm,
        host,
        callee,
        pack_call_site(a, argc, instr_pc, resume_pc),
    )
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
    if vm.heap.call_limit() != 0
        && vm.fuel > 1
        && let Some(date_proto) = vm.intrinsics.date_proto
        && vm.regs.get(slot).and_then(|v| v.as_object()) == vm.intrinsics.date_ctor
    {
        if argc == 0 {
            let time = crate::builtins::date_math::time_clip(host.now_ms());
            let id = crate::builtins::date::alloc_date_object(vm, date_proto, time.to_bits());
            set_reg(vm, slot, Value::from_object(id));
            return Ran::Done;
        }
        if argc >= 2
            && crate::builtins::date::construct_date_fields_fast(vm, host, date_proto, slot, argc)
        {
            return Ran::Done;
        }
    }
    construct_any(vm, host, a, argc, instr_pc, resume_pc)
}
#[inline(never)]
fn construct_any(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> Ran {
    let Some((site, _)) = current_site(vm, a, argc, instr_pc, resume_pc) else {
        return Ran::Unhandled;
    };
    let slot = site.caller_base + usize::from(a);
    let callee = vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED);
    let Some(callee_id) = callee.as_object() else {
        return settle_outcome(fail_constructor(vm, instr_pc, callee), vm, slot);
    };
    vm.safe_point(host);
    if vm.is_terminated() {
        return Ran::Unhandled;
    }
    // Direct `new Array(n)` cannot throw for non-negative i32 lengths and uses the fixed
    // Array.prototype, so skip SmallVec arg copying and native dispatch.
    if Some(callee_id) == vm.intrinsics.array_ctor && argc <= 1 {
        let len = if argc == 0 {
            Some(0u32)
        } else {
            vm.regs
                .get(slot + 1)
                .and_then(|v| v.as_i32())
                .and_then(|n| u32::try_from(n).ok())
        };
        if let Some(len) = len
            && let Ok(value) =
                crate::builtins::array_with_len_proto(vm, len, vm.intrinsics.array_proto)
        {
            set_reg(vm, slot, value);
            return Ran::Done;
        }
    }
    if argc <= 1
        && let Some(value) =
            super_call::construct_direct_error(vm, callee_id, slot, argc, resume_pc)
    {
        set_reg(vm, slot, value);
        return Ran::Done;
    }
    if super_call::push_construct(vm, MAX_CALL_DEPTH, callee_id, site).is_some() {
        return Ran::Caught;
    }
    let header = vm.heap.header(callee_id);
    if header.kind == ObjectKind::Closure {
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::SlowCall);
        let outcome = push_js_frame(vm, host, callee_id, site, true);
        return settle_outcome(outcome, vm, slot);
    }
    store_pc(vm, resume_pc);
    let args = read_call_args(vm, site.caller_base + usize::from(a) + 1, argc);
    let result = match header.kind {
        ObjectKind::NativeFn => {
            if header.flags & FLAG_CTOR == 0 || header.flags & FLAG_NON_CONSTRUCTIBLE != 0 {
                return settle_outcome(fail_constructor(vm, instr_pc, callee), vm, slot);
            }
            let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
                let outcome = fail_kind(vm, instr_pc, ErrorKind::InternalError, ERR_NATIVE_MISSING);
                return settle_outcome(outcome, vm, slot);
            };
            native.invoke(vm, host, callee, &args)
        }
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_construct(vm, header.host_handle(), callee, &args)
        }
        ObjectKind::Proxy => {
            crate::builtins::proxy::proxy_construct(vm, host, callee_id, &args, callee)
        }
        _ => return settle_outcome(fail_constructor(vm, instr_pc, callee), vm, slot),
    };
    match result {
        Ok(value) => {
            set_reg(vm, slot, value);
            Ran::Done
        }
        Err(error) => settle_outcome(fail_call(vm, instr_pc, error), vm, slot),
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
    if let Some(outcome) = host_method_call(vm, host, frame.chunk(), ic_index, site, receiver) {
        return settle(vm, slot, outcome);
    }
    let callee = match ic::get_prop_ic(
        vm,
        host,
        frame.chunk(),
        ic_index,
        receiver,
        instr_pc,
        super::frame::METHOD_GET_DST | u16::from(a),
    ) {
        OpResult::Value(value) => value,
        OpResult::Caught => return Ran::Caught,
        OpResult::Unhandled => return Ran::Unhandled,
    };
    set_reg(vm, slot, callee);
    call_known(
        vm,
        host,
        callee,
        pack_call_site(a, argc, instr_pc, resume_pc),
    )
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
    if args.len() > usize::from(u16::MAX) {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    }
    let (strict, arrow, generator, is_async, _) = chunk_layout(vm, chunk)?;
    let this = coerce_sloppy_this(vm, host, this, strict, arrow)?;
    if generator {
        let argc = args.len() as u16;
        return super::iter::create_suspended_generator(vm, host, callee, this, args, argc, true);
    }
    if is_async {
        return super::iter::call_async_fn(vm, host, callee, this, args);
    }
    push_invoke_frame(vm, callee, chunk, this, args)?;
    vm.run_to_completion_guarded(host)
}
/// Dispatches a Rust-initiated call; sole caller `Vm::call_value_weighted` keeps
/// `callee`, `this`, and `args` rooted across the entire call.
pub(super) fn call_value_inner(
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

/// Calls a native, host, or proxy callee out of line so the closure path's frame stays
/// small; `Vm::call_value_weighted` already roots `callee`, `this`, and `args`.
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
mod tests;
