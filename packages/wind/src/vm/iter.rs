// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator protocol records and cached for-in enumerators.

use crate::atom::Atom;
use crate::builtins::generator::GENERATOR_PROTO_GLOBAL;
use crate::builtins::symbol::{SYMBOL_ASYNC_ITERATOR, SYMBOL_ITERATOR};
use crate::compiler::bytecode::{
    CHECK_ASYNC_ITERATOR, CHECK_ITERATOR, CHECK_STEP_RESULT, ChunkFlags, YIELD_RETURN_PATH,
};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, GeneratorData, GeneratorState, ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, Value};

use super::{
    call_text, known_error, CallFrame, CallFrameCold, ExtOutcome, FRAME_HAS_COLD,
    FRAME_IS_GENERATOR, FRAME_IS_GUARDED, FRAME_IS_INVOKE, OpResult, RunStep, Vm, ops, property,
    property_cold,
};

#[rustfmt::skip]
fn type_error(message: &str) -> JsError { JsError::new(ErrorKind::TypeError, message) }
fn internal_error(message: &str) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}
fn stack_error() -> JsError {
    JsError::new(ErrorKind::RangeError, crate::vm::call::ERR_MAX_STACK)
}
#[rustfmt::skip]
fn iterator_atom() -> Atom { Atom::from_symbol(SYMBOL_ITERATOR) }
mod delegate;
pub(crate) use protocol::get_iterator;
use protocol::returns_receiver;
pub(crate) use protocol::{protocol_step, step_property};
mod seq;

#[derive(Clone, Copy)]
pub(crate) struct IterSite {
    pub base: usize,
    pub val_reg: u8,
    pub iter_reg: u8,
    pub payload: u32,
    pub instr_pc: u32,
}

#[path = "iter_gen.rs"]
mod iter_gen;
#[cfg(test)]
#[path = "iter_gen_tests.rs"]
mod iter_gen_tests;
pub use iter_gen::plain_array_items;
pub(crate) use iter_gen::{
    array_from_window, charge_dense_spread, collect_plain, collect_window_values, is_plain_map,
};

mod gen_step;

#[rustfmt::skip] mod gen_impl {
use super::*;


/// Returns whether the top call frame is an async generator frame.
pub(crate) fn is_async_gen_frame(vm: &Vm) -> bool {
    let Some(frame) = vm.frames.last().copied() else { return false; };
    if !frame.has_flag(FRAME_IS_GENERATOR) { return false; }
}

#[derive(Clone, Copy)]
pub(super) struct GenMeta { pub(super) pc: u32, pub(super) reg: u16, pub(super) yielded: Value, pub(super) delegate: Value, pub(super) next: Value, pub(super) yieldstar: bool, pub(super) initial: bool, pub(super) awaiting: bool, pub(super) phase: DelegatePhase }
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StepError { Thrown(Value), Error(JsError) }
pub(super) enum Delegation { Yield(Value), CompleteReturn(Value), ResumeBody(Value), Await { phase: DelegatePhase, value: Value } }
pub(super) enum StepResult { Done(Value), Yield(Value), Raw(Value) }

pub(super) fn hidden_global(vm: &Vm, name: &str) -> Option<Value> {
    let atom = vm.atoms.lookup(name)?;
    vm.hidden_global(atom)
}
pub(super) fn chunk_is_async(vm: &Vm, chunk: ChunkId) -> bool { vm.chunks.get(chunk).and_then(|e| e.flags()).is_some_and(|f| f.has(ChunkFlags::ASYNC)) }
pub(super) fn bool_value(value: bool) -> Value { if value { Value::TRUE } else { Value::FALSE } }
pub(super) fn data_meta(data: &GeneratorData) -> GenMeta {
    let Some(mut data) = vm.heap.generators.get_raw_mut_storing(payload, Value::UNDEFINED) else { return Value::UNDEFINED; };
}
fn set_proto(vm: &mut Vm, id: ObjectId, proto: ObjectId) {
    let mut header = vm.heap.header(id); header.proto = Some(proto);
    vm.heap.set_header(id, &header); vm.heap.shapes.bump_proto_for_object(id);
}
fn generator_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, closure: ObjectId, async_gen: bool) -> Result<Option<ObjectId>, JsError> {
    if async_gen {
        let shared = hidden_global(vm, HIDDEN_ASYNC_PROTO).and_then(Value::as_object);
        let own = property::get_property(vm, host, Value::from_object(closure), vm.atom_prototype).ok().and_then(Value::as_object);
        if let Some(proto_id) = own && let Some(shared) = shared && vm.heap.header(proto_id).proto == vm.intrinsics.object_proto {
            set_proto(vm, proto_id, shared);
        }
        return Ok(own.or(shared));
    }
    let value = property::get_property(vm, host, Value::from_object(closure), vm.atom_prototype)?;
    Ok(value.as_object().or(shared))
}
    let base = vm.enter_roots(); vm.root_temp(Value::from_object(closure));
    let mut header = ObjHeader::new(ObjectKind::Generator); header.shape = ShapeId::EMPTY; header.proto = proto_override.or(vm.intrinsics.object_proto);
    let value = Value::from_object(id); vm.root_temp(value);
    let gen_raw = vm.heap.generators.alloc_raw(GeneratorData {
        state,
    });
    let mut patched = vm.heap.header(id); patched.payload = u64::from(gen_raw); vm.heap.set_header(id, &patched);
    vm.exit_roots(base); Ok(value)
}
fn patch_generator_proto(vm: &mut Vm, gen_id: ObjectId, proto: Option<ObjectId>) {
    let mut header = vm.heap.header(gen_id); header.proto = proto.or(vm.intrinsics.object_proto);
}
    own.or(shared)
}
fn generator_object_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, closure: ObjectId) -> Result<Option<ObjectId>, JsError> {
    generator_proto(vm, host, closure, false)
}
/// Creates a suspended-start generator object after evaluating its parameter prologue.
pub(crate) fn create_suspended_generator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, closure: ObjectId, this: Value, args: &[Value], argc: u16, guarded: bool) -> Result<Value, JsError> {
    if let Some(generator) = create::create_plain(vm, closure, this, args, argc) { return Ok(generator); }
    let async_gen = chunk_is_async(vm, chunk);
    let prologue = super::iter_gen::prologue_of(vm, chunk).ok_or_else(|| internal_error("generator chunk is not resident"))?;
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(closure)); vm.root_temp(this);
    for &arg in args { vm.root_temp(arg); }
    let outcome = (|| -> Result<Value, JsError> {
        }
        let gen_id = gen_value.as_object().ok_or_else(|| internal_error("generator value is not an object"))?;
        vm.root_temp(gen_value);
        super::iter_gen::run_prologue_frame(vm, host, closure, prologue_chunk, gen_id, this, args, guarded)?;
        if async_gen {
        }
        patch_generator_proto(vm, gen_id, proto);
        Ok(gen_value)
    })();
    vm.exit_roots(base);
    outcome
}
fn generate_saved_regs(vm: &Vm, frame: CallFrame) -> Vec<Value> {
    let mut saved = vec![Value::UNDEFINED; count];
    let base = frame.reg_base() as usize;
    let end = (base + count).min(vm.regs.len());
    if end > base {
        saved[..end - base].copy_from_slice(&vm.regs[base..end]);
    }
    saved
}
fn suspend_generator(vm: &mut Vm, frame: CallFrame, gen_id: ObjectId, meta: GenMeta) -> ExtOutcome {
            resume::set_position(&mut data, frame.closure(), meta.pc, frame.argc(), meta.reg);
            resume::save_registers(&mut data, &vm.regs[start..end]);
        resume::set_position(&mut data, frame.closure(), meta.pc, frame.argc(), meta.reg);
        resume::save_registers(&mut data, &vm.regs[start..end]);
    }
    crate::vm::call::pop_frame_cleanup(vm, frame);
    ExtOutcome::Unhandled
}
}
pub(super) fn user_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, key: Value) -> Result<Value, StepError> {
    let base = vm.enter_roots(); vm.root_temp(obj); vm.root_temp(key);
    vm.exit_roots(base); outcome
}
pub(super) fn user_call(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, callee: Value, this: Value, args: &[Value]) -> Result<Value, StepError> {
}

fn iterator_next(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iterator: Value) -> Result<Value, StepError> {
    let base = vm.enter_roots(); vm.root_temp(iterator);
    let outcome = (|| -> Result<Value, StepError> {
        if !property::is_callable(vm, next) { return Err(StepError::Error(call_text::value_not_a_function(vm, next))); }
        Ok(next)
    })();
    vm.exit_roots(base); outcome
}

pub(super) fn iterator_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, async_gen: bool) -> Result<(Value, Value), StepError> {
    if async_gen {
        let method = user_get(vm, host, value, Value::from_symbol(SYMBOL_ASYNC_ITERATOR))?;
        if !method.is_nullish() {
            if !property::is_callable(vm, method) { return Err(StepError::Error(type_error("@@asyncIterator is not callable"))); }
            let iterator = user_call(vm, host, method, value, &[])?;
            if !iterator.is_object() { return Err(StepError::Error(known_error::not_an_object(vm, iterator, CHECK_ASYNC_ITERATOR))); }
            let next = iterator_next(vm, host, iterator)?;
            return Ok((iterator, next));
        }
    }
    let method = user_get(vm, host, value, Value::from_symbol(SYMBOL_ITERATOR))?;
    if method.is_nullish() || !property::is_callable(vm, method) { return Err(StepError::Error(known_error::value_not_iterable(vm, value))); }
    if !iterator.is_object() { return Err(StepError::Error(known_error::not_an_object(vm, iterator, CHECK_ITERATOR))); }
    let next = iterator_next(vm, host, iterator)?;
    if async_gen {
        let Some(create) = hidden_global(vm, "\0ks_async_from_sync_create") else {
            return Err(StepError::Error(internal_error("async from sync helper missing")));
        };
        let base = vm.enter_roots();
        vm.root_temp(create);
        vm.root_temp(iterator);
        vm.root_temp(next);
        let wrapper = vm.call_value(create, Value::UNDEFINED, &[iterator, next], host);
        vm.exit_roots(base);
        let wrapper = wrapper.map_err(StepError::Error)?;
        let wrapper_next = iterator_next(vm, host, wrapper)?;
        return Ok((wrapper, wrapper_next));
    }
    Ok((iterator, next))
}

pub(super) fn step_result(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, result: Value, async_gen: bool) -> Result<StepResult, StepError> {
    let base = vm.enter_roots(); vm.root_temp(result);
    let outcome = (|| -> Result<StepResult, StepError> {
        if !result.is_object() {
            let error = if async_gen {
                type_error("iterator result is not an object")
            } else {
                known_error::not_an_object(vm, result, CHECK_STEP_RESULT)
            };
            return Err(StepError::Error(error));
        }
        if async_gen {
            let done_key = crate::builtins::sval(vm, "done");
            let done = user_get(vm, host, result, done_key)?;
            let value_key = crate::builtins::sval(vm, "value");
            let value = user_get(vm, host, result, value_key)?;
            return Ok(if ops::to_boolean(vm, done) { StepResult::Done(value) } else { StepResult::Yield(value) });
        }
        if ops::to_boolean(vm, done) {
            return Ok(StepResult::Done(named_get(vm, host, result, Atom::VALUE)?));
        }
        Ok(StepResult::Raw(result))
    })();
    vm.exit_roots(base); outcome
}

enum StartDelegation { Done(Value), Yield { iterator: Value, next: Value, result: Value } }

fn start_delegation(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, async_gen: bool) -> Result<StartDelegation, StepError> {
    let (iterator, next) = iterator_from(vm, host, value, async_gen)?;
    let base = vm.enter_roots(); vm.root_temp(iterator); vm.root_temp(next);
    let outcome = (|| {
        let result = user_call(vm, host, next, iterator, &[Value::UNDEFINED])?; vm.root_temp(result);
        if async_gen { return Ok(StartDelegation::Yield { iterator, next, result }); }
        match step_result(vm, host, result, false)? {
            StepResult::Done(value) => Ok(StartDelegation::Done(value)),
            StepResult::Raw(result) => Ok(StartDelegation::Yield { iterator, next, result }),
            StepResult::Yield(_) => unreachable!(),
        }
    })();
    vm.exit_roots(base); outcome
}

    let result = match error {
        StepError::Thrown(value) => crate::vm::exception::raise_throw(vm, instr_pc, value),
        StepError::Error(error) => crate::vm::exception::raise_error(vm, instr_pc, error),
    };
    match result {
        OpResult::Caught => ExtOutcome::Caught,
        _ => ExtOutcome::Unhandled,
    }
}

fn suspend_prologue(vm: &mut Vm, frame: CallFrame) -> ExtOutcome {
    let Some(gen_id) = gen_id else { return ExtOutcome::Unhandled; };
    let regs = generate_saved_regs(vm, frame);
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
    }
    crate::vm::call::pop_frame_for_unwind(vm);
    ExtOutcome::Unhandled
}

/// Handles `yield`, `yield*` and async generator `await` suspension.
    handle_suspend(vm, host, value, dest, dest_reg, delegate, false, instr_pc)
}

pub(crate) fn handle_await(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, dest: usize, dest_reg: u16, instr_pc: u32) -> ExtOutcome {
    handle_suspend(vm, host, value, dest, dest_reg, false, true, instr_pc)
}

#[allow(clippy::too_many_arguments)]
fn handle_suspend(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, dest: usize, dest_reg: u16, delegate: bool, mut awaiting: bool, instr_pc: u32) -> ExtOutcome {
    let base = vm.enter_roots(); vm.root_temp(value);
    let mut yielded = value; let mut delegate_value = Value::UNDEFINED; let mut next_value = Value::UNDEFINED; let mut yieldstar = false;
    let mut phase = DelegatePhase::None;
    if delegate {
        match start_delegation(vm, host, value, async_gen) {
            Err(error) => { vm.exit_roots(base); return raise_step_error(vm, instr_pc, error); }
            Ok(StartDelegation::Done(result)) => { vm.exit_roots(base); if let Some(slot) = vm.regs.get_mut(dest) { *slot = result; } return ExtOutcome::Continue; }
            Ok(StartDelegation::Yield { iterator, next, result }) => {
                delegate_value = iterator; next_value = next; yielded = result; yieldstar = true;
                if async_gen { awaiting = true; phase = DelegatePhase::NextResult; }
                vm.root_temp(delegate_value); vm.root_temp(next_value); vm.root_temp(yielded);
            }
        }
    } else { vm.root_temp(yielded); }
    let meta = GenMeta { pc: instr_pc + 2, reg: dest_reg, yielded, delegate: delegate_value, next: next_value, yieldstar, initial: false, awaiting, phase };
    if frame.has_flag(FRAME_IS_INVOKE) && frame.has_flag(FRAME_IS_GENERATOR) {
        let Some(gen_id) = gen_id else { vm.exit_roots(base); return ExtOutcome::Unhandled; };
        let outcome = suspend_generator(vm, frame, gen_id, meta);
        vm.exit_roots(base); return outcome;
    }
    let regs = generate_saved_regs(vm, frame);
    let initial = GenMeta { initial: true, ..meta };
        Ok(p) => p, Err(error) => { vm.exit_roots(base); return raise_step_error(vm, instr_pc, StepError::Error(error)); }
    };
        Ok(v) => v, Err(error) => { vm.exit_roots(base); return raise_step_error(vm, instr_pc, StepError::Error(error)); }
    };
    if let Some(gen_id) = gen_value.as_object() {
    }
    vm.root_temp(gen_value);
    crate::vm::call::pop_frame_cleanup(vm, frame);
    if let Some(caller) = vm.frames.last().copied() {
        if let Some(slot) = vm.regs.get_mut(dest) { *slot = gen_value; }
    }
    vm.exit_roots(base); ExtOutcome::Caught
}

pub(super) fn complete_generator(vm: &mut Vm, payload: u32) {
    if let Some(mut d) = vm.heap.generators.get_raw_mut(payload) {
        d.state = GeneratorState::Completed;
        d.saved.clear();
    }
}
pub(super) fn is_async_frame(vm: &Vm, payload: u32) -> bool { vm.heap.generators.get_raw(payload).is_some_and(GeneratorData::is_async_queue) }
pub(super) fn done_result(vm: &mut Vm, payload: u32, value: Value) -> Result<Value, JsError> {
}
pub(super) fn closure_is_async(vm: &Vm, closure: Option<ObjectId>) -> bool {
    chunk_is_async(vm, chunk)
}

    let Some(guard) = crate::vm::NativeCallGuard::enter(vm) else {
        crate::vm::call::pop_frame_for_unwind(vm);
        return GenRun::Error(stack_error());
    };
    let vm = &mut *guard.vm;
}
    vm.pending_throw = None;
    if vm.is_terminated() {
        return Value::UNDEFINED;
    }
                if vm.is_terminated() || vm.pending_error.is_some() {
fn run_generator_loop_inner(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> GenRun {
    loop {
            RunStep::TierUpYield => continue,
            RunStep::Return(value) => {
                if let Some(error) = vm.terminated_error().or_else(|| vm.pending_error.take()) {
                    vm.pending_throw = None;
                    return GenRun::Error(error);
                }
                if let Some(thrown) = vm.pending_throw.take() { return GenRun::Throw(thrown); }
                return GenRun::Return(value);
            }
        }
    }
}

}
#[allow(clippy::too_many_arguments)]
    let mut cold = CallFrameCold::new();
    cold.dynamic_env = Some(gen_id);
    let Some(cold_id) = vm.alloc_cold_frame(cold) else {
        return Err(crate::error::range_error("Maximum call stack size exceeded"));
    };
    let cold_idx = cold_id.raw();
    if let Some(error) = inject {
        let ipc = meta.pc.saturating_sub(2);
        let outcome = match error {
            StepError::Thrown(v) => crate::vm::exception::raise_throw(vm, ipc, v),
            StepError::Error(e) => crate::vm::exception::raise_error(vm, ipc, e),
        };
        if matches!(outcome, OpResult::Unhandled) {
            complete_generator(vm, payload);
            if let Some(e) = vm.terminated_error() { vm.pending_throw = None; vm.pending_error = None; return Err(e); }
            if let Some(e) = vm.pending_error.take() { return Err(e); }
        }
    }
    match run_generator_loop(vm, host, guarded) {
        GenRun::Return(value) => {
            let state = vm.heap.generators.get_raw(payload).map(|d| d.state).unwrap_or(GeneratorState::Completed);
            complete_generator(vm, payload);
            Ok(Ran::Returned(value))
        }
        GenRun::Error(error) => { complete_generator(vm, payload); Err(error) }
    }
}

pub(crate) use super::gen_step::generator_method;
pub(super) use super::gen_step::step_frame;

}
pub(crate) use gen_impl::{
};
#[cfg(test)]
mod tests;
