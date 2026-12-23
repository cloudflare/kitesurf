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
use crate::vm::{VmRunGuard, caught_value};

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

/// Changes the queue through a closure, because the arena counts the buffers of a record
/// again when its borrow ends, and that has to happen before the VM is used for more.
fn update_queue<T>(
    vm: &mut Vm,
    generator: ObjectId,
    change: impl FnOnce(&mut AsyncQueue) -> T,
) -> Option<T> {
    let payload = vm.heap.header(generator).payload as u32;
    let mut data = vm.heap.generators.get_raw_mut(payload)?;
    data.extra.as_deref_mut()?.queue.as_mut().map(change)
}

fn set_state(vm: &mut Vm, generator: ObjectId, state: AsyncState) {
    update_queue(vm, generator, |queue| queue.state = state);
}

fn first_completion(vm: &Vm, generator: ObjectId) -> Option<Completion> {
    let request = queue(vm, generator)?.first()?;
    Some(request.completion)
}

/// Turns a fresh generator into an async one. The queue is what tells them apart, so the
/// methods of plain generators refuse the object from here on.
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

fn advance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    op: GenOp,
    sent: Value,
) -> Stop {
    let outcome = VmRunGuard::run(vm, |vm| step_frame(vm, host, generator, op, sent, false));
    let returned = match outcome {
        Ok(Ok(value)) => value,
        Ok(Err(reason)) => return Stop::Throw(reason),
        Err(error) => return Stop::Throw(caught_value(vm, &error)),
    };
    let payload = vm.heap.header(generator).payload as u32;
    match suspension(vm, payload) {
        None => Stop::Return(returned),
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
    let request = update_queue(vm, generator, AsyncQueue::pop);
    let Some(AsyncRequest { promise, .. }) = request.flatten() else {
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
            Stop::Await(value) => (AsyncStage::Body, value),
            Stop::Yield(value) => (AsyncStage::Yield, value),
            Stop::Delegated(value) => {
                vm.root_temp(value);
                return finish_yield(vm, host, generator, value);
            }
            Stop::Return(value) => return finish_body(vm, host, generator, Ok(value)),
            Stop::Throw(reason) => return finish_body(vm, host, generator, Err(reason)),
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
    let payload = vm.heap.header(generator).payload as u32;
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        data.saved = Vec::new();
        data.extra = None;
    }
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
    let has_body = state != AsyncState::Completed;
    match (state, completion) {
        (AsyncState::Executing | AsyncState::Draining, _) => {}
        (AsyncState::SuspendedYield, _) | (AsyncState::SuspendedStart, Completion::Normal(_)) => {
            resume(vm, host, generator, completion);
        }
        (AsyncState::SuspendedStart | AsyncState::Completed, _) => {
            if has_body {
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
                let request = AsyncRequest {
                    completion,
                    promise,
                };
                add_request(vm, host, generator, request);
            }
            None => {
                let message = "AsyncGenerator method called on incompatible receiver";
                let reason = caught_value(vm, &type_error(message));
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
