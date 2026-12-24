// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async generators: the frame of a generator plus the queue of calls that wait for it.
//! The first request belongs to the running body, and settling it is what a `yield` does.

use super::gen_impl::*;
use super::*;
use crate::builtins::promise::{
    await_value, is_plain_promise, new_promise, reject_promise, resolve_promise,
    wait_for as promise_wait_for,
};
use crate::builtins::with_roots;
use crate::compiler::bytecode::{ExtOp, suspend_in_use, suspend_into_temp};
use crate::heap::data::{
    GEN_FLAG_ASYNC, GEN_FLAG_AWAITING, GEN_FLAG_INITIAL, GEN_FLAG_INLINE_THIS, GEN_FLAG_YIELDSTAR,
    GEN_PHASE_MASK, GEN_PHASE_SHIFT,
};
use crate::heap::{AsyncQueue, AsyncRequest, AsyncStage, AsyncState, Completion, Reaction};
use crate::vm::{NATIVE_WORK_PER_STEP, VmRunGuard, caught_value};

/// Why the body stopped. Values that `yield*` passes on are kept apart, because only an
/// ordinary `yield` awaits its operand.
enum Stop {
    Await(Value),
    Yield(Value),
    Delegated(Value),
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
        let reject = GEN_FLAG_YIELDSTAR | GEN_FLAG_INITIAL | (GEN_PHASE_MASK << GEN_PHASE_SHIFT);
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
        let slot = base + usize::from(reg as u8);
        if slot < frame.reg_end() as usize {
            vm.regs[slot] = sent;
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
    let Some(AsyncRequest { promise, .. }) = request else {
        return;
    };
    vm.root_temp(Value::from_object(promise));
    match outcome
        .and_then(|value| gen_result(vm, value, done).map_err(|error| caught_value(vm, &error)))
    {
        Ok(result) => {
            vm.root_temp(result);
            resolve_promise(vm, host, promise, result);
        }
        Err(reason) => reject_promise(vm, host, promise, reason),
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
    awaiting: bool,
    instr_pc: u32,
    saved_upvalues: Vec<(u16, crate::value::UpvalId)>,
    into_temp: bool,
) {
    data.state = GeneratorState::SuspendedYield;
    data.flags = (data.flags & GEN_FLAG_ASYNC) | if awaiting { GEN_FLAG_AWAITING } else { 0 };
    data.argc = frame.argc();
    data.pc = instr_pc + 2;
    data.reg = dest_reg;
    data.closure = Some(frame.closure());
    data.saved.clear();
    data.saved.extend_from_slice(registers);
    if into_temp && let Some(slot) = data.saved.get_mut(usize::from(dest_reg as u8)) {
        *slot = Value::UNDEFINED;
    }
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
    let suspend = super::suspend_before(
        vm,
        frame.chunk(),
        instr_pc + 2,
        &[ExtOp::Yield, ExtOp::YieldStar, ExtOp::Await],
    );
    let in_use = suspend
        .and_then(|(_, payload, _)| suspend_in_use(payload))
        .map_or(count, usize::from);
    let into_temp = suspend.is_some_and(|(_, payload, _)| suspend_into_temp(payload));
    let kept = (base + super::first_unkept_register(in_use, frame.argc())).min(end);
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
        let registers = vm.regs.get(base..kept).unwrap_or(&[]);
        if fast {
            if let Some(mut data) = vm.heap.generators.get_raw_mut_same_bytes(payload) {
                store_suspend(
                    &mut data,
                    registers,
                    frame,
                    value,
                    dest_reg,
                    awaiting,
                    instr_pc,
                    saved_upvalues,
                    into_temp,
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
                awaiting,
                instr_pc,
                saved_upvalues,
                into_temp,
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
    generator: ObjectId,
    mut round: Round,
    guarded: bool,
) {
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
                        promise,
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
