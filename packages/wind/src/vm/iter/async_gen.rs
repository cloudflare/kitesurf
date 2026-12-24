// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async generators: the frame of a generator plus the queue of calls that wait for it.
//! The first request belongs to the running body, and settling it is what a `yield` does.

use super::gen_impl::*;
use super::*;
use crate::builtins::promise::{await_value, new_promise, reject_promise, resolve_promise};
use crate::builtins::with_roots;
use crate::heap::data::GEN_FLAG_ASYNC;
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
    let payload = vm.heap.header(generator).payload as u32;
    vm.heap
        .generators
        .get_raw(payload)?
        .extra
        .as_deref()?
        .queue
        .as_ref()
}

fn set_state(vm: &mut Vm, generator: ObjectId, state: AsyncState) {
    let payload = vm.heap.header(generator).payload as u32;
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
        let payload = vm.heap.header(id).payload as u32;
        if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
            data.flags |= GEN_FLAG_ASYNC;
            data.extra_mut().queue = Some(AsyncQueue::default());
        }
    }
    generator
}

#[optimize(size)]
fn advance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    op: GenOp,
    sent: Value,
    guarded: bool,
) -> Stop {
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
    let payload = vm.heap.header(generator).payload as u32;
    match suspension(vm, payload) {
        None => Stop::Return(value),
        Some(Suspension::Await) => Stop::Await(take_yielded(vm, payload)),
        Some(Suspension::Yield) => Stop::Yield(take_yielded(vm, payload)),
        Some(Suspension::Delegated) => Stop::Delegated(take_yielded(vm, payload)),
    }
}

/// Settles the oldest request. The caller has opened a root frame that holds `generator`
/// and the value in `outcome`.
#[optimize(size)]
fn settle_request(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    outcome: Result<Value, Value>,
    done: bool,
) {
    let payload = vm.heap.header(generator).payload as u32;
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
#[optimize(size)]
fn wait_for(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    stage: AsyncStage,
    value: Value,
) -> Result<(), Value> {
    vm.root_temp(value);
    let reaction = Reaction::AsyncGenerator { generator, stage };
    await_value(vm, host, value, reaction).map_err(|error| {
        let reason = caught_value(vm, &error);
        vm.root_temp(reason);
        reason
    })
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
#[optimize(size)]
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
#[optimize(size)]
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

#[optimize(size)]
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

#[optimize(size)]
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
#[optimize(size)]
fn finish_yield(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    value: Value,
    guarded: bool,
) {
    drive(vm, host, generator, Round::Yield(value), guarded);
}

#[optimize(size)]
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
#[optimize(size)]
fn drain(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, generator: ObjectId) {
    loop {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(generator));
        let Some(completion) = first_completion(vm, generator) else {
            let payload = vm.heap.header(generator).payload as u32;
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
#[optimize(size)]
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

#[optimize(size)]
fn add_request(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    request: AsyncRequest,
) {
    let completion = request.completion;
    let payload = vm.heap.header(generator).payload as u32;
    let state = vm.heap.generators.get_raw_mut(payload).map(|mut data| {
        let queue = data.extra_mut().queue.get_or_insert_with(|| {
            let mut queue = AsyncQueue::default();
            queue.state = AsyncState::Completed;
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
                let payload = vm.heap.header(generator).payload as u32;
                complete_generator(vm, payload);
            }
            set_state(vm, generator, AsyncState::Draining);
            drain(vm, host, generator);
        }
    }
}

#[optimize(size)]
fn is_async_generator(vm: &Vm, value: Value) -> Option<ObjectId> {
    let id = value.as_object()?;
    let (kind, payload) = vm.heap.kind_payload_of(id);
    let data = (kind == ObjectKind::Generator).then(|| vm.heap.generators.get_raw(payload));
    data.flatten()?.is_async_queue().then_some(id)
}

#[optimize(size)]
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
    ($name:ident, $completion:path) => {
        #[optimize(size)]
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
method!(async_generator_return, Completion::Return);
method!(async_generator_throw, Completion::Throw);
