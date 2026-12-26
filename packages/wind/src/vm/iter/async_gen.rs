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

mod cold;
use cold::{advance_slow, drain, fail_for_await_step, finish_delegated, finish_yield_slow};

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
    let payload = vm.heap.kind_payload_of(generator).1;
    let data = vm.heap.generators.get_raw(payload)?;
    Some(data.extra.as_deref()?.queue.as_ref()?.first()?.completion)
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
    let reg_end =
        crate::vm::call::push_async_generator_end(vm, closure, base, pc, argc, flags)? as usize;
    vm.regs[base - 1] = Value::from_object(generator);
    {
        let registers = &mut vm.regs[base..reg_end];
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
        if slot < reg_end {
            vm.regs[slot] = value;
        }
    }
    let ran = run_async_gen_loop(vm, host, guarded);
    Some(match ran {
        Ok(value) => {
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
                None => Stop::Return(value),
            }
        }
        Err(reason) => Stop::Throw(reason),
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
    try_step_plain(vm, host, generator, op, sent, guarded)
        .unwrap_or_else(|| advance_slow(vm, host, generator, op, sent, guarded))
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
    let (flags, is_async_gen, base) = {
        let Some(frame) = vm.frames.last() else {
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
        (flags, is_async_gen, frame.reg_base() as usize)
    };
    let val_reg = arg0 as u8;
    let iter_reg = (arg0 >> 8) as u8;
    let Some(exhausted_reg) = iter_reg.checked_add(2) else {
        return ExtOutcome::Continue;
    };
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
    let (async_queue, idle) = {
        let Some(data) = vm.heap.generators.get_raw(payload_index) else {
            return ExtOutcome::Continue;
        };
        let idle = data
            .extra
            .as_deref()
            .and_then(|extra| extra.queue.as_ref())
            .is_none_or(|queue| {
                queue.is_empty()
                    && !matches!(queue.state, AsyncState::Executing | AsyncState::Draining)
            });
        (data.is_async_queue(), idle)
    };
    if !async_queue || !crate::builtins::promise::protocol_is_intact(vm) || !idle {
        return ExtOutcome::Continue;
    }
    let stepped_pc = (i64::from(instr_pc) + 2 + super::super::sign_extend_24(payload)) as u32;
    let packed_reg = u16::from(val_reg) | (u16::from(exhausted_reg) << 8);
    if is_async_gen {
        suspend_invoke_fast_at(
            vm,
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
        return super::async_fn::park_for_await_inline(vm, host, usize::from(iter_reg), packed_reg);
    }
    vm.await_suspend = super::async_fn::FOR_AWAIT_SUSPEND
        | (u32::from(exhausted_reg) << 16)
        | (u32::from(val_reg) << 8)
        | u32::from(iter_reg);
    ExtOutcome::Unhandled
}

fn deliver_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: AsyncTarget,
    outcome: Result<Value, Value>,
    done: bool,
) {
    match target {
        AsyncTarget::Promise(promise) => {
            vm.root_temp(Value::from_object(promise));
            let result = outcome.and_then(|value| {
                gen_result(vm, value, done).map_err(|error| caught_value(vm, &error))
            });
            match result {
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
    deliver_target(vm, host, target, outcome, done);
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
    match value.as_object() {
        None => {
            enqueue_reaction(vm, host, reaction, Ok(value));
            Ok(())
        }
        Some(id) if is_plain_promise(vm, id) => {
            promise_wait_for(vm, host, value, reaction);
            Ok(())
        }
        Some(id)
            if vm.heap.kind_of(id) != ObjectKind::Promise
                && crate::vm::lookup_data(vm, id, vm.atom_then)
                    .is_some_and(|then| !then.is_object()) =>
        {
            enqueue_reaction(vm, host, reaction, Ok(value));
            Ok(())
        }
        Some(_) => wait_for_slow(vm, host, value, reaction),
    }
}

#[cold]
#[inline(never)]
fn wait_for_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    reaction: Reaction,
) -> Result<(), Value> {
    vm.root_temp(value);
    await_value(vm, host, value, reaction).map_err(|error| {
        let reason = caught_value(vm, &error);
        vm.root_temp(reason);
        reason
    })
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn store_suspend_slow(
    vm: &mut Vm,
    payload: u32,
    base: usize,
    end: usize,
    closure: ObjectId,
    argc: u16,
    value: Value,
    dest_reg: u16,
    extra_flags: u8,
    resume_pc: u32,
) {
    let saved_upvalues = if vm.open_upvals_top > base as u32 {
        crate::vm::upvalue::suspend_upvalues(vm, base as u32)
    } else {
        Vec::new()
    };
    let registers = vm.regs.get(base..end).unwrap_or(&[]);
    let mut mark_write = false;
    if let Some(mut data) = vm.heap.generators.get_raw_mut_removing(payload) {
        mark_write =
            data.closure != Some(closure) || value.is_gc_managed() || !saved_upvalues.is_empty();
        data.state = GeneratorState::SuspendedYield;
        data.flags = (data.flags & GEN_FLAG_ASYNC) | extra_flags;
        data.argc = argc;
        data.pc = resume_pc;
        data.reg = dest_reg;
        data.closure = Some(closure);
        data.saved.clear();
        if data.saved.capacity() < registers.len() {
            data.saved.reserve_exact(registers.len());
        }
        data.saved.resize(registers.len(), Value::UNDEFINED);
        mark_write |= super::resume::copy_values(registers, &mut data.saved);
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
    if mark_write {
        vm.heap.generators.note_write(payload);
    }
}

pub(super) fn suspend_invoke_fast(
    vm: &mut Vm,
    value: Value,
    dest_reg: u16,
    awaiting: bool,
    instr_pc: u32,
) -> ExtOutcome {
    let extra_flags = if awaiting { GEN_FLAG_AWAITING } else { 0 };
    suspend_invoke_fast_at(vm, value, dest_reg, extra_flags, instr_pc + 2)
}

#[allow(clippy::too_many_arguments)]
fn suspend_invoke_fast_at(
    vm: &mut Vm,
    value: Value,
    dest_reg: u16,
    extra_flags: u8,
    resume_pc: u32,
) -> ExtOutcome {
    let (reg_base, reg_end, closure, argc) = {
        let Some(frame) = vm.frames.last() else {
            return ExtOutcome::Unhandled;
        };
        (
            frame.reg_base(),
            frame.reg_end(),
            frame.closure(),
            frame.argc(),
        )
    };
    let base = reg_base as usize;
    let Some(gen_id) = vm
        .regs
        .get(base.wrapping_sub(1))
        .and_then(|v| v.as_object())
    else {
        return ExtOutcome::Unhandled;
    };
    let payload = vm.heap.kind_payload_of(gen_id).1;
    let count = (reg_end - reg_base) as usize;
    let end = (base + count).min(vm.regs.len());
    let mut need_slow = vm.open_upvals_top > reg_base;
    let mut mark_write = false;
    if !need_slow {
        let registers = vm.regs.get(base..end).unwrap_or(&[]);
        if let Some(data) = vm.heap.generators.slot_mut(payload) {
            if data.saved.len() == registers.len()
                && let Some(extra) = data.extra.as_deref_mut()
            {
                mark_write = data.closure != Some(closure) || value.is_gc_managed();
                data.state = GeneratorState::SuspendedYield;
                data.flags = (data.flags & GEN_FLAG_ASYNC) | extra_flags;
                data.argc = argc;
                data.pc = resume_pc;
                data.reg = dest_reg;
                data.closure = Some(closure);
                mark_write |= super::resume::copy_values(registers, &mut data.saved);
                extra.yielded = value;
                extra.delegate = Value::UNDEFINED;
                extra.next = Value::UNDEFINED;
            } else {
                need_slow = true;
            }
        }
    }
    if need_slow {
        store_suspend_slow(
            vm,
            payload,
            base,
            end,
            closure,
            argc,
            value,
            dest_reg,
            extra_flags,
            resume_pc,
        );
    } else if mark_write {
        vm.heap.generators.note_write(payload);
    }
    crate::vm::call::pop_top_frame_fast(vm);
    ExtOutcome::Unhandled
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
    mut op: GenOp,
    mut sent: Value,
    guarded: bool,
) {
    let mut hops = 0usize;
    loop {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(generator));
        if sent.is_gc_managed() {
            vm.root_temp(sent);
        }
        let next = match advance(vm, host, generator, op, sent, guarded) {
            Stop::Await(value) => match wait_for(vm, host, generator, AsyncStage::Body, value) {
                Ok(()) => None,
                Err(reason) => Some((GenOp::Throw, reason)),
            },
            Stop::Yield(value) => match wait_for(vm, host, generator, AsyncStage::Yield, value) {
                Ok(()) => None,
                Err(reason) => Some((GenOp::Throw, reason)),
            },
            Stop::Delegated(value) => finish_delegated(vm, host, generator, value),
            Stop::ForAwait(inner) => {
                vm.root_temp(Value::from_object(inner));
                follow_for_await(vm, host, generator, inner, &mut hops).map(|next_gen| {
                    generator = next_gen;
                    (GenOp::Next, Value::UNDEFINED)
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
        };
        vm.exit_roots(base);
        match next {
            Some((next_op, next_sent)) => {
                op = next_op;
                sent = next_sent;
            }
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
    if !enqueue_for_await(vm, payload, reaction) {
        enqueue_reaction(vm, host, reaction, Ok(Value::EMPTY));
        return;
    }
    drive(vm, host, inner, GenOp::Next, Value::UNDEFINED, guarded);
}

#[inline(always)]
fn try_charge_step(vm: &mut Vm) -> bool {
    if vm.fuel == u64::MAX {
        return true;
    }
    if vm.fuel <= 1 {
        vm.fuel = 0;
        return false;
    }
    vm.fuel -= 1;
    true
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
    let overflow = vm.frames.len() + *hops >= crate::vm::frame::MAX_CALL_DEPTH;
    if overflow || !try_charge_step(vm) {
        fail_for_await_step(vm, host, reaction, overflow);
        return None;
    }
    *hops += 1;
    let payload = vm.heap.kind_payload_of(inner).1;
    if !enqueue_for_await(vm, payload, reaction) {
        enqueue_reaction(vm, host, reaction, Ok(Value::EMPTY));
        return None;
    }
    Some(inner)
}

fn enqueue_for_await(vm: &mut Vm, inner_payload: u32, reaction: Reaction) -> bool {
    let outcome = vm.heap.generators.slot_mut(inner_payload).and_then(|data| {
        if data.state == GeneratorState::Completed {
            return None;
        }
        let queue = data.extra.as_deref_mut().and_then(|e| e.queue.as_mut());
        if let Some(queue) = queue
            && queue.is_empty()
        {
            queue.push_empty(AsyncRequest {
                completion: Completion::Normal(Value::UNDEFINED),
                target: AsyncTarget::Reaction(reaction),
            });
            queue.state = AsyncState::Executing;
            return Some(true);
        }
        Some(false)
    });
    match outcome {
        None => false,
        Some(true) => {
            vm.heap.generators.note_write(inner_payload);
            true
        }
        Some(false) => {
            push_for_await_slow(vm, inner_payload, reaction);
            true
        }
    }
}

#[cold]
#[inline(never)]
fn push_for_await_slow(vm: &mut Vm, inner_payload: u32, reaction: Reaction) {
    let request = AsyncRequest {
        completion: Completion::Normal(Value::UNDEFINED),
        target: AsyncTarget::Reaction(reaction),
    };
    if let Some(mut data) = vm.heap.generators.get_raw_mut(inner_payload) {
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
    drive(vm, host, generator, op, sent, guarded);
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
    let payload = vm.heap.kind_payload_of(generator).1;
    let popped = vm.heap.generators.slot_mut(payload).and_then(|data| {
        let queue = data.extra.as_deref_mut()?.queue.as_mut()?;
        let req = queue.pop()?;
        let empty = queue.is_empty();
        if empty && matches!(req.target, AsyncTarget::Reaction(_)) {
            queue.state = AsyncState::SuspendedYield;
        }
        Some((req.target, empty))
    });
    if let Some((AsyncTarget::Reaction(reaction), true)) = popped {
        enqueue_reaction(vm, host, reaction, Ok(value));
        return;
    }
    finish_yield_slow(vm, host, generator, value, popped, guarded);
}

#[inline(never)]
fn finish_body(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    outcome: Result<Value, Value>,
) {
    let payload = vm.heap.kind_payload_of(generator).1;
    let (mut fast, mut popped) = (None, None);
    if let Some(mut data) = vm.heap.generators.get_raw_mut_removing(payload) {
        data.state = GeneratorState::Completed;
        data.flags &= GEN_FLAG_ASYNC;
        data.pc = 0;
        data.closure = None;
        if let Some(extra) = data.extra.as_deref_mut() {
            extra.yielded = Value::UNDEFINED;
            extra.delegate = Value::UNDEFINED;
            extra.next = Value::UNDEFINED;
            extra.saved_upvalues.clear();
        }
        let req = data
            .extra
            .as_deref_mut()
            .and_then(|e| e.queue.as_mut())
            .and_then(AsyncQueue::pop);
        let empty = data
            .extra
            .as_deref()
            .and_then(|e| e.queue.as_ref())
            .is_none_or(AsyncQueue::is_empty);
        match req {
            Some(AsyncRequest {
                target: AsyncTarget::Reaction(reaction),
                ..
            }) if empty => {
                data.saved = Vec::new();
                data.extra = None;
                fast = Some(reaction);
            }
            other => {
                if let Some(queue) = data.extra.as_deref_mut().and_then(|e| e.queue.as_mut()) {
                    queue.state = AsyncState::Draining;
                }
                data.saved.clear();
                popped = other.map(|request| request.target);
            }
        }
    }
    if let Some(reaction) = fast {
        let outcome = match outcome {
            Ok(_) => Ok(Value::EMPTY),
            Err(r) => Err(r),
        };
        enqueue_reaction(vm, host, reaction, outcome);
        return;
    }
    finish_body_slow(vm, host, generator, outcome, popped);
}

#[cold]
#[inline(never)]
fn finish_body_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    outcome: Result<Value, Value>,
    popped_target: Option<AsyncTarget>,
) {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(generator));
    let (Ok(value) | Err(value)) = outcome;
    vm.root_temp(value);
    if let Some(target) = popped_target {
        deliver_target(vm, host, target, outcome, true);
    }
    drain(vm, host, generator);
    vm.exit_roots(base);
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
