// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async generators: the frame of a generator plus the queue of calls that wait for it.
//! The first request belongs to the running body, and settling it is what a `yield` does.

use super::gen_impl::*;
use super::*;
use crate::builtins::promise::{
    await_value, enqueue_reaction, is_plain_promise, new_promise, reject_promise, resolve_promise,
    wait_for as promise_wait_for,
};
use crate::builtins::with_roots;
use crate::heap::data::{
    GEN_FLAG_ASYNC, GEN_FLAG_AWAITING, GEN_FLAG_FOR_AWAIT, GEN_FLAG_INITIAL, GEN_FLAG_INLINE_THIS,
    GEN_FLAG_YIELDSTAR,
};
use crate::heap::promise::AsyncTarget;
use crate::heap::{AsyncQueue, AsyncRequest, AsyncStage, AsyncState, Completion, Reaction};
use crate::vm::frame::{FRAME_HAS_PARKED, FRAME_IS_ASYNC};
use crate::vm::{NATIVE_WORK_PER_STEP, VmRunGuard, caught_value};

/// Why the body stopped. Values that `yield*` passes on are kept apart, because only an
/// ordinary `yield` awaits its operand.
enum Stop {
    Await(Value),
    Yield(Value),
    Delegated(Value),
    ForAwait(ObjectId),
    Return(Value),
    Throw(Value),
}

fn queue(vm: &Vm, generator: ObjectId) -> Option<&AsyncQueue> {
    let payload = vm.heap.kind_payload_of(generator).1;
    vm.heap
        .generators
        .get_raw(payload)?
        .extra
        .as_deref()?
        .queue
        .as_ref()
}

fn set_state(vm: &mut Vm, generator: ObjectId, state: AsyncState) {
    let payload = vm.heap.kind_payload_of(generator).1;
    if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)
        && let Some(queue) = data
            .extra
            .as_deref_mut()
            .and_then(|extra| extra.queue.as_mut())
    {
        queue.state = state;
    }
}

fn first_completion(vm: &Vm, generator: ObjectId) -> Option<Completion> {
    Some(queue(vm, generator)?.first()?.completion)
}

/// Turns a fresh generator into an async one. The queue is what tells them apart, so the
/// methods of plain generators refuse the object from here on.
#[optimize(size)]
pub(super) fn make_async(vm: &mut Vm, generator: Value) -> Value {
    if let Some(id) = generator.as_object() {
        let payload = vm.heap.kind_payload_of(id).1;
        if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
            data.flags |= GEN_FLAG_ASYNC;
            data.extra_mut().queue = Some(AsyncQueue::default());
        }
    }
    generator
}

fn try_step_plain(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    op: GenOp,
    sent: Value,
    guarded: bool,
) -> Option<Stop> {
    if op != GenOp::Next || vm.frames.len() >= crate::vm::frame::MAX_CALL_DEPTH {
        return None;
    }
    if vm.parked_gen.is_some() {
        super::resume::spill_parked(vm);
    }
    let payload = vm.heap.kind_payload_of(generator).1;
    let (closure, started, pc, reg, argc, has_upvals) = {
        let data = vm.heap.generators.get_raw(payload)?;
        if !matches!(
            data.state,
            GeneratorState::SuspendedStart | GeneratorState::SuspendedYield
        ) {
            return None;
        }
        let reject = GEN_FLAG_YIELDSTAR | GEN_FLAG_INITIAL;
        if data.flags & reject != 0 {
            return None;
        }
        let closure = data.closure?;
        let started = data.state == GeneratorState::SuspendedYield;
        let pc = if data.flags & GEN_FLAG_INLINE_THIS != 0 {
            0
        } else {
            data.pc
        };
        (
            closure,
            started,
            pc,
            data.reg,
            data.argc,
            data.has_upvalues(),
        )
    };
    let base = vm.register_top() + 1;
    let flags = FRAME_IS_INVOKE | FRAME_IS_GENERATOR | if guarded { FRAME_IS_GUARDED } else { 0 };
    let place = Place {
        pc,
        flags,
        cold_idx: 0,
        ..Place::new(base, usize::from(argc))
    };
    let frame = crate::vm::call::push_async_generator(vm, closure, place)?;
    vm.regs[base - 1] = Value::from_object(generator);
    {
        let registers = &mut vm.regs[base..frame.reg_end() as usize];
        if let Some(mut data) = vm
            .heap
            .generators
            .get_raw_mut_storing(payload, Value::UNDEFINED)
        {
            restore_regs(&mut data, registers);
        }
    }
    if has_upvals {
        super::resume::reopen_captured(vm, payload, base);
    }
    if started {
        let (offset, value) = if sent.is_empty() {
            (usize::from(reg >> 8), Value::TRUE)
        } else {
            (usize::from(reg as u8), sent)
        };
        let slot = base + offset;
        if slot < frame.reg_end() as usize {
            vm.regs[slot] = value;
        }
    }
    let ran = if guarded {
        run_generator_loop(vm, host, true)
    } else {
        VmRunGuard::run(vm, |vm| run_generator_loop(vm, host, false))
    };
    Some(match ran {
        GenRun::Return(value) => {
            let suspended = vm
                .heap
                .generators
                .get_raw_mut_storing(payload, Value::UNDEFINED)
                .and_then(|mut data| {
                    if data.state != GeneratorState::SuspendedYield {
                        return None;
                    }
                    let yielded = data
                        .extra
                        .as_deref_mut()
                        .map(|extra| core::mem::take(&mut extra.yielded))
                        .unwrap_or_default();
                    Some((data.flags, yielded))
                });
            match suspended {
                Some((flags, yielded)) => {
                    if flags & GEN_FLAG_FOR_AWAIT != 0 {
                        return Some(Stop::ForAwait(yielded.as_object()?));
                    }
                    if flags & GEN_FLAG_AWAITING != 0 {
                        Stop::Await(yielded)
                    } else if flags & GEN_FLAG_YIELDSTAR != 0 {
                        Stop::Delegated(yielded)
                    } else {
                        Stop::Yield(yielded)
                    }
                }
                None => {
                    complete_generator(vm, payload);
                    Stop::Return(value)
                }
            }
        }
        GenRun::Throw(reason) => {
            complete_generator(vm, payload);
            Stop::Throw(reason)
        }
        GenRun::Error(error) => {
            complete_generator(vm, payload);
            Stop::Throw(caught_value(vm, &error))
        }
    })
}

fn advance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    op: GenOp,
    sent: Value,
    guarded: bool,
) -> Stop {
    if let Some(stop) = try_step_plain(vm, host, generator, op, sent, guarded) {
        return stop;
    }
    let outcome = if guarded && vm.frames.len() < crate::vm::frame::MAX_CALL_DEPTH {
        step_frame(vm, host, generator, op, sent, true)
    } else {
        VmRunGuard::run(vm, |vm| step_frame(vm, host, generator, op, sent, false))
    };
    let returned = match outcome {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(reason)) => Err(reason),
        Err(error) => Err(caught_value(vm, &error)),
    };
    let value = match returned {
        Ok(value) => value,
        Err(reason) => return Stop::Throw(reason),
    };
    let payload = vm.heap.kind_payload_of(generator).1;
    match suspension(vm, payload) {
        None => Stop::Return(value),
        Some(Suspension::Await) => Stop::Await(take_yielded(vm, payload)),
        Some(Suspension::Yield) => Stop::Yield(take_yielded(vm, payload)),
        Some(Suspension::Delegated) => Stop::Delegated(take_yielded(vm, payload)),
    }
}

/// Steps an async generator iterator straight into the awaiting async function or generator.
/// Returns `Continue` for any changed protocol or busy queue so the bytecode fallback runs.
#[inline(never)]
pub(crate) fn async_iter_step_op(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    arg0: u16,
    payload: u32,
    instr_pc: u32,
) -> ExtOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return ExtOutcome::Continue;
    };
    let flags = frame.flags();
    if flags & FRAME_HAS_PARKED != 0 {
        return ExtOutcome::Continue;
    }
    let is_async_fn = flags & FRAME_IS_ASYNC != 0 && flags & FRAME_IS_GENERATOR == 0;
    let is_async_gen = flags & (FRAME_IS_INVOKE | FRAME_IS_GENERATOR)
        == (FRAME_IS_INVOKE | FRAME_IS_GENERATOR)
        && !frame.has_cold()
        && frame.cold_idx() == 0;
    if !is_async_fn && !is_async_gen {
        return ExtOutcome::Continue;
    }
    let val_reg = arg0 as u8;
    let iter_reg = (arg0 >> 8) as u8;
    let Some(exhausted_reg) = iter_reg.checked_add(2) else {
        return ExtOutcome::Continue;
    };
    let base = frame.reg_base() as usize;
    let iter_slot = base + usize::from(iter_reg);
    let Some(iter) = vm.regs.get(iter_slot).copied() else {
        return ExtOutcome::Continue;
    };
    let Some(iter_id) = iter.as_object() else {
        return ExtOutcome::Continue;
    };
    let Some(next) = vm.regs.get(iter_slot + 1).copied() else {
        return ExtOutcome::Continue;
    };
    if vm.intrinsics.async_generator.next.is_none()
        || next.as_object() != vm.intrinsics.async_generator.next
    {
        return ExtOutcome::Continue;
    }
    let (kind, payload_index) = vm.heap.kind_payload_of(iter_id);
    if kind != ObjectKind::Generator {
        return ExtOutcome::Continue;
    }
    let async_queue = vm
        .heap
        .generators
        .get_raw(payload_index)
        .is_some_and(GeneratorData::is_async_queue);
    if !async_queue || !crate::builtins::promise::protocol_is_intact(vm) {
        return ExtOutcome::Continue;
    }
    let idle = queue(vm, iter_id).is_none_or(|queue| {
        queue.first().is_none()
            && !matches!(queue.state, AsyncState::Executing | AsyncState::Draining)
    });
    if !idle {
        return ExtOutcome::Continue;
    }
    let stepped_pc = (i64::from(instr_pc) + 2 + super::super::sign_extend_24(payload)) as u32;
    let packed_reg = u16::from(val_reg) | (u16::from(exhausted_reg) << 8);
    if is_async_gen {
        suspend_invoke_fast_at(
            vm,
            frame,
            Value::from_object(iter_id),
            packed_reg,
            GEN_FLAG_AWAITING | GEN_FLAG_FOR_AWAIT,
            stepped_pc,
        );
        return ExtOutcome::Unhandled;
    }
    if let Some(top) = vm.frames.last_mut() {
        top.set_pc(stepped_pc);
    }
    if flags & FRAME_IS_INVOKE == 0 {
        let mut updated = frame;
        updated.set_pc(stepped_pc);
        return super::async_fn::park_for_await_inline(
            vm,
            host,
            updated,
            usize::from(iter_reg),
            packed_reg,
        );
    }
    vm.await_suspend = super::async_fn::FOR_AWAIT_SUSPEND
        | (u32::from(exhausted_reg) << 16)
        | (u32::from(val_reg) << 8)
        | u32::from(iter_reg);
    ExtOutcome::Unhandled
}

/// Settles the oldest request. The caller has opened a root frame that holds `generator`
/// and the value in `outcome`.
fn settle_request(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    outcome: Result<Value, Value>,
    done: bool,
) {
    let payload = vm.heap.kind_payload_of(generator).1;
    let request = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)
        .and_then(|mut data| {
            data.extra
                .as_deref_mut()?
                .queue
                .as_mut()
                .and_then(AsyncQueue::pop)
        });
    let Some(AsyncRequest { target, .. }) = request else {
        return;
    };
    match target {
        AsyncTarget::Promise(promise) => {
            vm.root_temp(Value::from_object(promise));
            match outcome.and_then(|value| {
                gen_result(vm, value, done).map_err(|error| caught_value(vm, &error))
            }) {
                Ok(result) => {
                    vm.root_temp(result);
                    resolve_promise(vm, host, promise, result);
                }
                Err(reason) => reject_promise(vm, host, promise, reason),
            }
        }
        AsyncTarget::Reaction(reaction) => {
            let outcome = match outcome {
                Ok(_) if done => Ok(Value::EMPTY),
                Ok(value) => Ok(value),
                Err(reason) => Err(reason),
            };
            enqueue_reaction(vm, host, reaction, outcome);
        }
    }
}

/// Subscribes the generator to `value`. The error of a `constructor` getter comes back as
/// the reason that the waiting code has to see instead of an outcome.
fn wait_for(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    stage: AsyncStage,
    value: Value,
) -> Result<(), Value> {
    let reaction = Reaction::AsyncGenerator { generator, stage };
    let direct = match value.as_object() {
        None => true,
        Some(id) if is_plain_promise(vm, id) => true,
        Some(id) => {
            vm.heap.kind_of(id) != ObjectKind::Promise
                && crate::vm::lookup_data(vm, id, vm.atom_then)
                    .is_some_and(|then| !then.is_object())
        }
    };
    if direct {
        promise_wait_for(vm, host, value, reaction);
        return Ok(());
    }
    vm.root_temp(value);
    await_value(vm, host, value, reaction).map_err(|error| {
        let reason = caught_value(vm, &error);
        vm.root_temp(reason);
        reason
    })
}

#[allow(clippy::too_many_arguments)]
fn store_suspend(
    data: &mut GeneratorData,
    registers: &[Value],
    frame: CallFrame,
    value: Value,
    dest_reg: u16,
    extra_flags: u8,
    resume_pc: u32,
    saved_upvalues: Vec<(u16, crate::value::UpvalId)>,
) {
    data.state = GeneratorState::SuspendedYield;
    data.flags = (data.flags & GEN_FLAG_ASYNC) | extra_flags;
    data.argc = frame.argc();
    data.pc = resume_pc;
    data.reg = dest_reg;
    data.closure = Some(frame.closure());
    data.saved.clear();
    data.saved.extend_from_slice(registers);
    for &(offset, _) in &saved_upvalues {
        if let Some(slot) = data.saved.get_mut(usize::from(offset)) {
            *slot = Value::UNDEFINED;
        }
    }
    let extra = data.extra_mut();
    extra.yielded = value;
    extra.delegate = Value::UNDEFINED;
    extra.next = Value::UNDEFINED;
    extra.saved_upvalues = saved_upvalues;
}

pub(super) fn suspend_invoke_fast(
    vm: &mut Vm,
    frame: CallFrame,
    value: Value,
    dest_reg: u16,
    awaiting: bool,
    instr_pc: u32,
) -> ExtOutcome {
    let extra_flags = if awaiting { GEN_FLAG_AWAITING } else { 0 };
    suspend_invoke_fast_at(vm, frame, value, dest_reg, extra_flags, instr_pc + 2)
}

fn suspend_invoke_fast_at(
    vm: &mut Vm,
    frame: CallFrame,
    value: Value,
    dest_reg: u16,
    extra_flags: u8,
    resume_pc: u32,
) -> ExtOutcome {
    let base = frame.reg_base() as usize;
    let Some(gen_id) = vm
        .regs
        .get(base.wrapping_sub(1))
        .and_then(|value| value.as_object())
    else {
        return ExtOutcome::Unhandled;
    };
    let payload = vm.heap.kind_payload_of(gen_id).1;
    let count = (frame.reg_end() - frame.reg_base()) as usize;
    let end = (base + count).min(vm.regs.len());
    let saved_upvalues = if vm.open_upvals_top > frame.reg_base() {
        crate::vm::upvalue::suspend_upvalues(vm, frame.reg_base())
    } else {
        Vec::new()
    };
    let fast = saved_upvalues.is_empty()
        && vm
            .heap
            .generators
            .get_raw(payload)
            .is_some_and(|data| data.extra.is_some() && data.saved.capacity() >= count);
    {
        let registers = vm.regs.get(base..end).unwrap_or(&[]);
        if fast {
            if let Some(mut data) = vm.heap.generators.get_raw_mut_same_bytes(payload) {
                store_suspend(
                    &mut data,
                    registers,
                    frame,
                    value,
                    dest_reg,
                    extra_flags,
                    resume_pc,
                    saved_upvalues,
                );
            }
        } else if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
            if data.saved.capacity() < count {
                data.saved.reserve_exact(count);
            }
            store_suspend(
                &mut data,
                registers,
                frame,
                value,
                dest_reg,
                extra_flags,
                resume_pc,
                saved_upvalues,
            );
        }
    }
    crate::vm::call::pop_frame_cleanup(vm, frame);
    ExtOutcome::Unhandled
}

/// One round of the loop: either resume the body or answer a `yield`.
enum Round {
    Body(GenOp, Value),
    Yield(Value),
}

/// What a waited request is doing when the loop looks at the queue again.
enum Waiting {
    Resume(GenOp, Value),
    Wait,
    Done,
    Failed(Value),
}

/// Takes the next waiting request after a settled yield. The promise for it stays queued
/// until the body yields again or ends, so a nested call still sees it at the front.
fn next_waiting(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, generator: ObjectId) -> Waiting {
    let Some(completion) = first_completion(vm, generator) else {
        return Waiting::Done;
    };
    if let Err(error) = vm.charge_work(NATIVE_WORK_PER_STEP) {
        let reason = caught_value(vm, &error);
        vm.root_temp(reason);
        return Waiting::Failed(reason);
    }
    set_state(vm, generator, AsyncState::Executing);
    match completion {
        Completion::Normal(value) => Waiting::Resume(GenOp::Next, value),
        Completion::Throw(reason) => Waiting::Resume(GenOp::Throw, reason),
        Completion::Return(value) => {
            match wait_for(vm, host, generator, AsyncStage::Return, value) {
                Ok(()) => Waiting::Wait,
                Err(reason) => Waiting::Resume(GenOp::Throw, reason),
            }
        }
    }
}

/// Runs the body and the requests it answers in one loop, so a delegation that yields
/// through many queued requests uses no stack for them. Each round has its own roots.
fn drive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mut generator: ObjectId,
    mut round: Round,
    guarded: bool,
) {
    let mut hops = 0usize;
    loop {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(generator));
        let next = match round {
            Round::Yield(value) => {
                vm.root_temp(value);
                settle_request(vm, host, generator, Ok(value), false);
                match next_waiting(vm, host, generator) {
                    Waiting::Resume(op, sent) => Some(Round::Body(op, sent)),
                    Waiting::Wait => None,
                    Waiting::Done => {
                        set_state(vm, generator, AsyncState::SuspendedYield);
                        None
                    }
                    Waiting::Failed(reason) => {
                        finish_body(vm, host, generator, Err(reason));
                        None
                    }
                }
            }
            Round::Body(op, sent) => {
                vm.root_temp(sent);
                match advance(vm, host, generator, op, sent, guarded) {
                    Stop::Await(value) => {
                        match wait_for(vm, host, generator, AsyncStage::Body, value) {
                            Ok(()) => None,
                            Err(reason) => Some(Round::Body(GenOp::Throw, reason)),
                        }
                    }
                    Stop::Yield(value) => {
                        match wait_for(vm, host, generator, AsyncStage::Yield, value) {
                            Ok(()) => None,
                            Err(reason) => Some(Round::Body(GenOp::Throw, reason)),
                        }
                    }
                    Stop::Delegated(value) => {
                        vm.root_temp(value);
                        settle_request(vm, host, generator, Ok(value), false);
                        match next_waiting(vm, host, generator) {
                            Waiting::Resume(op, sent) => Some(Round::Body(op, sent)),
                            Waiting::Wait => None,
                            Waiting::Done => {
                                set_state(vm, generator, AsyncState::SuspendedYield);
                                None
                            }
                            Waiting::Failed(reason) => {
                                finish_body(vm, host, generator, Err(reason));
                                None
                            }
                        }
                    }
                    Stop::ForAwait(inner) => {
                        vm.root_temp(Value::from_object(inner));
                        follow_for_await(vm, host, generator, inner, &mut hops).map(|next_gen| {
                            generator = next_gen;
                            Round::Body(GenOp::Next, Value::UNDEFINED)
                        })
                    }
                    Stop::Return(value) => {
                        vm.root_temp(value);
                        finish_body(vm, host, generator, Ok(value));
                        None
                    }
                    Stop::Throw(reason) => {
                        vm.root_temp(reason);
                        finish_body(vm, host, generator, Err(reason));
                        None
                    }
                }
            }
        };
        vm.exit_roots(base);
        match next {
            Some(next_round) => round = next_round,
            None => return,
        }
    }
}

/// Advances `inner` for a waiting `for await` without allocating a promise or result object.
/// A completed generator answers with `Value::EMPTY` so the caller marks its loop exhausted.
pub(super) fn step_for_await(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    inner: ObjectId,
    reaction: Reaction,
    guarded: bool,
) {
    let payload = vm.heap.kind_payload_of(inner).1;
    let Some(state) = vm.heap.generators.get_raw(payload).map(|data| data.state) else {
        enqueue_reaction(vm, host, reaction, Ok(Value::EMPTY));
        return;
    };
    if state == GeneratorState::Completed {
        enqueue_reaction(vm, host, reaction, Ok(Value::EMPTY));
        return;
    }
    push_for_await_request(vm, inner, reaction);
    drive(
        vm,
        host,
        inner,
        Round::Body(GenOp::Next, Value::UNDEFINED),
        guarded,
    );
}

fn follow_for_await(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    inner: ObjectId,
    hops: &mut usize,
) -> Option<ObjectId> {
    let reaction = Reaction::AsyncGenerator {
        generator,
        stage: AsyncStage::Body,
    };
    let charged = if vm.frames.len() + *hops >= crate::vm::frame::MAX_CALL_DEPTH {
        Err(stack_error())
    } else {
        vm.charge_work(NATIVE_WORK_PER_STEP)
    };
    if let Err(error) = charged {
        let reason = caught_value(vm, &error);
        vm.root_temp(reason);
        enqueue_reaction(vm, host, reaction, Err(reason));
        return None;
    }
    *hops += 1;
    let payload = vm.heap.kind_payload_of(inner).1;
    let completed = vm
        .heap
        .generators
        .get_raw(payload)
        .is_some_and(|data| data.state == GeneratorState::Completed);
    if completed {
        enqueue_reaction(vm, host, reaction, Ok(Value::EMPTY));
        return None;
    }
    push_for_await_request(vm, inner, reaction);
    Some(inner)
}

fn push_for_await_request(vm: &mut Vm, inner: ObjectId, reaction: Reaction) {
    let payload = vm.heap.kind_payload_of(inner).1;
    let request = AsyncRequest {
        completion: Completion::Normal(Value::UNDEFINED),
        target: AsyncTarget::Reaction(reaction),
    };
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        let queue = data
            .extra_mut()
            .queue
            .get_or_insert_with(AsyncQueue::default);
        queue.push(request);
        queue.state = AsyncState::Executing;
    }
}

fn run_body(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    op: GenOp,
    sent: Value,
    guarded: bool,
) {
    drive(vm, host, generator, Round::Body(op, sent), guarded);
}

fn resume(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, generator: ObjectId, completion: Completion) {
    set_state(vm, generator, AsyncState::Executing);
    match completion {
        Completion::Normal(value) => run_body(vm, host, generator, GenOp::Next, value, false),
        Completion::Throw(reason) => run_body(vm, host, generator, GenOp::Throw, reason, false),
        Completion::Return(value) => {
            if let Err(reason) = wait_for(vm, host, generator, AsyncStage::Return, value) {
                run_body(vm, host, generator, GenOp::Throw, reason, false);
            }
        }
    }
}

/// Answers the request that led to a `yield`. If another one is waiting, the body goes on
/// with it at once, before any other job runs.
fn finish_yield(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    value: Value,
    guarded: bool,
) {
    drive(vm, host, generator, Round::Yield(value), guarded);
}

fn finish_body(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    outcome: Result<Value, Value>,
) {
    let (Ok(value) | Err(value)) = outcome;
    vm.root_temp(value);
    set_state(vm, generator, AsyncState::Draining);
    settle_request(vm, host, generator, outcome, true);
    drain(vm, host, generator);
}

/// Answers what is left once the body has ended. Only `return` can wait here, because its
/// operand is awaited even though no code is left to see it.
fn drain(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, generator: ObjectId) {
    loop {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(generator));
        let Some(completion) = first_completion(vm, generator) else {
            let payload = vm.heap.kind_payload_of(generator).1;
            if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
                data.saved = Vec::new();
                data.extra = None;
            }
            vm.exit_roots(base);
            return;
        };
        let outcome = match vm.charge_work(NATIVE_WORK_PER_STEP) {
            Err(error) => {
                let reason = caught_value(vm, &error);
                vm.root_temp(reason);
                Err(reason)
            }
            Ok(()) => match completion {
                Completion::Normal(_) => Ok(Value::UNDEFINED),
                Completion::Throw(reason) => {
                    vm.root_temp(reason);
                    Err(reason)
                }
                Completion::Return(value) => {
                    vm.root_temp(value);
                    match wait_for(vm, host, generator, AsyncStage::Drain, value) {
                        Ok(()) => {
                            vm.exit_roots(base);
                            return;
                        }
                        Err(reason) => Err(reason),
                    }
                }
            },
        };
        settle_request(vm, host, generator, outcome, true);
        vm.exit_roots(base);
    }
}

/// Continues after an awaited promise settled. The job that calls this has opened a root
/// frame that holds the generator and the value in `outcome`.
#[inline(never)]
pub(crate) fn resume_async_generator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    stage: AsyncStage,
    outcome: Result<Value, Value>,
    guarded: bool,
) {
    match (stage, outcome) {
        (AsyncStage::Drain, outcome) => {
            settle_request(vm, host, generator, outcome, true);
            drain(vm, host, generator);
        }
        (_, Err(reason)) => run_body(vm, host, generator, GenOp::Throw, reason, guarded),
        (AsyncStage::Body, Ok(value)) => run_body(vm, host, generator, GenOp::Next, value, guarded),
        (AsyncStage::Return, Ok(value)) => {
            run_body(vm, host, generator, GenOp::Return, value, guarded)
        }
        (AsyncStage::Yield, Ok(value)) => finish_yield(vm, host, generator, value, guarded),
    }
}

fn add_request(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    request: AsyncRequest,
) {
    let completion = request.completion;
    let payload = vm.heap.kind_payload_of(generator).1;
    let state = vm.heap.generators.get_raw_mut(payload).map(|mut data| {
        let initial = if data.state == GeneratorState::SuspendedStart {
            AsyncState::SuspendedStart
        } else {
            AsyncState::Completed
        };
        let queue = data.extra_mut().queue.get_or_insert_with(|| {
            let mut queue = AsyncQueue::default();
            queue.state = initial;
            queue
        });
        queue.push(request);
        queue.state
    });
    let Some(state) = state else {
        return;
    };
    match (state, completion) {
        (AsyncState::Executing | AsyncState::Draining, _) => {}
        (AsyncState::SuspendedYield, _) | (AsyncState::SuspendedStart, Completion::Normal(_)) => {
            resume(vm, host, generator, completion);
        }
        (AsyncState::SuspendedStart | AsyncState::Completed, _) => {
            if state != AsyncState::Completed {
                let payload = vm.heap.kind_payload_of(generator).1;
                complete_generator(vm, payload);
            }
            set_state(vm, generator, AsyncState::Draining);
            drain(vm, host, generator);
        }
    }
}

fn is_async_generator(vm: &Vm, value: Value) -> Option<ObjectId> {
    let id = value.as_object()?;
    let (kind, payload) = vm.heap.kind_payload_of(id);
    let data = (kind == ObjectKind::Generator).then(|| vm.heap.generators.get_raw(payload));
    data.flatten()?.is_async_queue().then_some(id)
}

fn call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    completion: Completion,
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(completion.value());
        let promise = new_promise(vm);
        vm.root_temp(Value::from_object(promise));
        match is_async_generator(vm, this) {
            Some(generator) => {
                add_request(
                    vm,
                    host,
                    generator,
                    AsyncRequest {
                        completion,
                        target: AsyncTarget::Promise(promise),
                    },
                );
            }
            None => {
                let error = type_error("AsyncGenerator method called on incompatible receiver");
                let reason = caught_value(vm, &error);
                reject_promise(vm, host, promise, reason);
            }
        }
        Ok(Value::from_object(promise))
    })
}

macro_rules! method {
    ($(#[$meta:meta])* $name:ident, $completion:path) => {
        $(#[$meta])*
        pub(crate) fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let value = args.first().copied().unwrap_or(Value::UNDEFINED);
            call(vm, host, this, $completion(value))
        }
    };
}

method!(async_generator_next, Completion::Normal);
method!(
    #[optimize(size)]
    async_generator_return,
    Completion::Return
);
method!(
    #[optimize(size)]
    async_generator_throw,
    Completion::Throw
);
