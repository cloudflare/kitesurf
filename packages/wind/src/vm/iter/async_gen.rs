// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async generators: the frame of a generator plus the queue of calls that wait for it.
//! The first request belongs to the running body, and settling it is what a `yield` does.

use super::gen_impl::*;
use super::*;
use crate::builtins::promise::{await_value, new_promise, reject_promise, resolve_promise};
use crate::builtins::with_roots;
use crate::heap::{AsyncQueue, AsyncRequest, AsyncStage, AsyncState, Completion, Reaction};
use crate::vm::{VmRunGuard, caught_value};

/// Why the body stopped. Values that `yield*` passes on are kept apart, because only an
/// ordinary `yield` awaits its operand.
enum Stop {
    Wait(AsyncStage, Value),
    Delegated(Value),
    Done(Result<Value, Value>),
}

fn set_state(vm: &mut Vm, generator: ObjectId, state: AsyncState) {
    let payload = vm.heap.header(generator).payload as u32;
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload)
        && let Some(queue) = data.queue.as_deref_mut()
    {
        queue.state = state;
    }
}

fn first_completion(vm: &Vm, generator: ObjectId) -> Option<Completion> {
    let payload = vm.heap.header(generator).payload as u32;
    let request = vm
        .heap
        .generators
        .get_raw(payload)?
        .queue
        .as_deref()?
        .first()?;
    Some(request.completion)
}

/// Turns a fresh generator into an async one. The queue is what tells them apart, so the
/// methods of plain generators refuse the object from here on.
pub(super) fn make_async(vm: &mut Vm, generator: Value) -> Value {
    if let Some(id) = generator.as_object() {
        let payload = vm.heap.header(id).payload as u32;
        if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
            data.queue = Some(Box::default());
        }
    }
    generator
}

fn advance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    op: GenOp,
    sent: Value,
) -> Stop {
    let outcome = VmRunGuard::run(vm, |vm| step_frame(vm, host, generator, op, sent, false));
    let returned = match outcome {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(reason)) => Err(reason),
        Err(error) => Err(caught_value(vm, &error)),
    };
    if returned.is_err() {
        return Stop::Done(returned);
    }
    let payload = vm.heap.header(generator).payload as u32;
    match suspension(vm, payload) {
        None => Stop::Done(returned),
        Some(Suspension::Await) => Stop::Wait(AsyncStage::Body, take_yielded(vm, payload)),
        Some(Suspension::Yield) => Stop::Wait(AsyncStage::Yield, take_yielded(vm, payload)),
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
    let payload = vm.heap.header(generator).payload as u32;
    let request = vm
        .heap
        .generators
        .get_raw_mut(payload)
        .and_then(|mut data| data.queue.as_deref_mut().and_then(AsyncQueue::pop));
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
    vm.root_temp(value);
    let reaction = Reaction::AsyncGenerator { generator, stage };
    await_value(vm, host, value, reaction).map_err(|error| {
        let reason = caught_value(vm, &error);
        vm.root_temp(reason);
        reason
    })
}

fn run_body(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    mut op: GenOp,
    mut sent: Value,
) {
    loop {
        let (stage, value) = match advance(vm, host, generator, op, sent) {
            Stop::Wait(stage, value) => (stage, value),
            Stop::Delegated(value) => {
                vm.root_temp(value);
                return finish_yield(vm, host, generator, value);
            }
            Stop::Done(outcome) => return finish_body(vm, host, generator, outcome),
        };
        let Err(reason) = wait_for(vm, host, generator, stage, value) else {
            return;
        };
        (op, sent) = (GenOp::Throw, reason);
    }
}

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

/// Answers the request that led to a `yield`. If another one is waiting, the body goes on
/// with it at once, before any other job runs.
fn finish_yield(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, generator: ObjectId, value: Value) {
    settle_request(vm, host, generator, Ok(value), false);
    match first_completion(vm, generator) {
        Some(completion) => resume(vm, host, generator, completion),
        None => set_state(vm, generator, AsyncState::SuspendedYield),
    }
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
    while let Some(completion) = first_completion(vm, generator) {
        let outcome = match completion {
            Completion::Normal(_) => Ok(Value::UNDEFINED),
            Completion::Throw(reason) => Err(reason),
            Completion::Return(value) => {
                match wait_for(vm, host, generator, AsyncStage::Drain, value) {
                    Ok(()) => return,
                    Err(reason) => Err(reason),
                }
            }
        };
        settle_request(vm, host, generator, outcome, true);
    }
    set_state(vm, generator, AsyncState::Completed);
}

/// Continues after an awaited promise settled. The job that calls this has opened a root
/// frame that holds the generator and the value in `outcome`.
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
        (AsyncStage::Yield, Ok(value)) => finish_yield(vm, host, generator, value),
    }
}

fn add_request(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    request: AsyncRequest,
) {
    let completion = request.completion;
    let payload = vm.heap.header(generator).payload as u32;
    let Some(mut data) = vm.heap.generators.get_raw_mut(payload) else {
        return;
    };
    let Some(queue) = data.queue.as_deref_mut() else {
        return;
    };
    queue.push(request);
    let state = queue.state;
    drop(data);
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

fn is_async_generator(vm: &Vm, value: Value) -> Option<ObjectId> {
    let id = value.as_object()?;
    let (kind, payload) = vm.heap.kind_payload_of(id);
    (kind == ObjectKind::Generator && vm.heap.generators.get_raw(payload)?.queue.is_some())
        .then_some(id)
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
    ($name:ident, $completion:path) => {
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
