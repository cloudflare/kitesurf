// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async generators: a generator frame plus the queue of calls that wait for it.

use super::gen_impl::*;
use super::*;
use crate::builtins::promise::{await_value, new_promise, reject_promise};
use crate::builtins::with_roots;
use crate::heap::data::GEN_FLAG_ASYNC;
use crate::heap::{AsyncQueue, AsyncRequest, AsyncStage, AsyncState, Completion, Reaction};
use crate::vm::{NATIVE_WORK_PER_STEP, VmRunGuard, caught_value};

/// Why the body stopped; values that `yield*` passes on are kept apart from `yield`.
enum Stop {
    Await(Value),
    Yield(Value),
    Delegated(Value),
    Return(Value),
    Throw(Value),
}

fn first_completion(vm: &Vm, generator: ObjectId) -> Option<Completion> {
    let payload = vm.heap.header(generator).payload as u32;
    let data = vm.heap.generators.get_raw(payload)?;
    Some(data.extra.as_deref()?.queue.as_ref()?.first()?.completion)
}

/// Changes the queue through a short borrow so arena accounting ends before more VM use.
fn set_state(vm: &mut Vm, generator: ObjectId, state: AsyncState) {
    let payload = vm.heap.header(generator).payload as u32;
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload)
        && let Some(extra) = data.extra.as_deref_mut()
        && let Some(queue) = extra.queue.as_mut()
    {
        queue.state = state;
    }
}

/// Turns a fresh generator into an async one; the queue tells the two kinds apart.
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
) -> Stop {
    let value = match VmRunGuard::run(vm, |vm| step_frame(vm, host, generator, op, sent, false)) {
        Ok(Ok(value)) => value,
        Ok(Err(reason)) => return Stop::Throw(reason),
        Err(error) => return Stop::Throw(caught_value(vm, &error)),
    };
    let payload = vm.heap.header(generator).payload as u32;
    match suspension(vm, payload) {
        None => Stop::Return(value),
        Some(Suspension::Await) => Stop::Await(take_yielded(vm, payload)),
        Some(Suspension::Yield) => Stop::Yield(take_yielded(vm, payload)),
        Some(Suspension::Delegated) => Stop::Delegated(take_yielded(vm, payload)),
    }
}

/// Settles the oldest request; the caller roots `generator` and `outcome`.
#[inline(never)]
#[optimize(size)]
fn settle_request(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    outcome: Result<Value, Value>,
    done: bool,
) {
    let payload = vm.heap.header(generator).payload as u32;
    let mut request = None;
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload)
        && let Some(extra) = data.extra.as_deref_mut()
        && let Some(queue) = extra.queue.as_mut()
    {
        request = queue.pop();
    }
    let Some(AsyncRequest { promise, .. }) = request else {
        return;
    };
    vm.root_temp(Value::from_object(promise));
    let outcome = match outcome {
        Ok(value) => gen_result(vm, value, done).map_err(|error| caught_value(vm, &error)),
        Err(reason) => Err(reason),
    };
    settle_promise(vm, host, promise, outcome);
}

/// Subscribes the generator to `value`; a `constructor` error becomes the reason.
#[inline(never)]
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

/// Takes the next waiting request; its promise stays queued until the body yields again.
#[inline(never)]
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

#[inline(never)]
#[optimize(size)]
fn wait_or_throw(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    stage: AsyncStage,
    value: Value,
) -> Option<Round> {
    match wait_for(vm, host, generator, stage, value) {
        Ok(()) => None,
        Err(reason) => Some(Round::Body(GenOp::Throw, reason)),
    }
}

#[inline(never)]
#[optimize(size)]
fn after_yield(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    value: Value,
) -> Option<Round> {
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

/// Runs the body and its requests in one loop, with no stack per queued request.
#[optimize(size)]
fn drive(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, generator: ObjectId, mut round: Round) {
    loop {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(generator));
        let next = match round {
            Round::Yield(value) => {
                vm.root_temp(value);
                after_yield(vm, host, generator, value)
            }
            Round::Body(op, sent) => {
                vm.root_temp(sent);
                match advance(vm, host, generator, op, sent) {
                    Stop::Await(value) => {
                        wait_or_throw(vm, host, generator, AsyncStage::Body, value)
                    }
                    Stop::Yield(value) => {
                        wait_or_throw(vm, host, generator, AsyncStage::Yield, value)
                    }
                    Stop::Delegated(value) => {
                        vm.root_temp(value);
                        after_yield(vm, host, generator, value)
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
) {
    drive(vm, host, generator, Round::Body(op, sent));
}

#[optimize(size)]
fn resume(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, generator: ObjectId, completion: Completion) {
    set_state(vm, generator, AsyncState::Executing);
    match completion {
        Completion::Normal(value) => run_body(vm, host, generator, GenOp::Next, value),
        Completion::Throw(reason) => run_body(vm, host, generator, GenOp::Throw, reason),
        Completion::Return(value) => {
            if let Err(reason) = wait_for(vm, host, generator, AsyncStage::Return, value) {
                run_body(vm, host, generator, GenOp::Throw, reason);
            }
        }
    }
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

/// Answers what is left after the body ended; only `return` can wait here.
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

/// Continues after an awaited promise settled; the caller roots the reaction values.
#[optimize(size)]
pub(crate) fn resume_async_generator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    stage: AsyncStage,
    outcome: Result<Value, Value>,
) {
    match (stage, outcome) {
        (AsyncStage::Drain, outcome) => {
            settle_request(vm, host, generator, outcome, true);
            drain(vm, host, generator);
        }
        (_, Err(reason)) => run_body(vm, host, generator, GenOp::Throw, reason),
        (AsyncStage::Body, Ok(value)) => run_body(vm, host, generator, GenOp::Next, value),
        (AsyncStage::Return, Ok(value)) => run_body(vm, host, generator, GenOp::Return, value),
        (AsyncStage::Yield, Ok(value)) => drive(vm, host, generator, Round::Yield(value)),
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
    (kind == ObjectKind::Generator && vm.heap.generators.get_raw(payload)?.is_async_queue())
        .then_some(id)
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
        if let Some(generator) = is_async_generator(vm, this) {
            add_request(
                vm,
                host,
                generator,
                AsyncRequest {
                    completion,
                    promise,
                },
            );
        } else {
            let error = type_error("AsyncGenerator method called on incompatible receiver");
            let reason = caught_value(vm, &error);
            reject_promise(vm, host, promise, reason);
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
