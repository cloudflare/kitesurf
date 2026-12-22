// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async functions. Their frame suspends like a generator's, but only this file resumes it,
//! so an `await` needs no iterator result and cannot meet a `next` that the page replaced.

use super::gen_impl::*;
use super::*;
use crate::builtins::promise::{await_value, new_promise, reject_promise, resolve_promise};
use crate::builtins::with_roots;
use crate::heap::Reaction;
use crate::vm::{VmRunGuard, caught_value};

/// How a function used its turn. An error that is not a thrown value has already become
/// the error object that a `catch` in the function would have seen.
enum Turn {
    Await(Value),
    Return(Value),
    Throw(Value),
}

fn take_turn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: ObjectId,
    input: Result<Value, Value>,
    guarded: bool,
) -> Turn {
    let payload = vm.heap.header(frame).payload as u32;
    let suspended = vm.heap.generators.get_raw_mut(payload).map(|mut data| {
        let resumed = data.state == GeneratorState::SuspendedYield;
        (resumed, core::mem::take(&mut data.saved))
    });
    let Some((resumed, saved)) = suspended else {
        return Turn::Return(Value::UNDEFINED);
    };
    let meta = saved_meta(&saved);
    let (deliver, inject) = match input {
        Ok(value) => (Some(value), None),
        Err(reason) => (None, Some(StepError::Thrown(reason))),
    };
    let write = resumed && inject.is_none();
    let ran = VmRunGuard::run(vm, |vm| {
        run_generator_body(
            vm, host, frame, payload, saved, meta, deliver, inject, write, guarded,
        )
    });
    match ran {
        Ok(Ran::Suspended) => Turn::Await(take_yielded(vm, payload)),
        Ok(Ran::Returned(value)) => Turn::Return(value),
        Ok(Ran::Thrown(reason)) => Turn::Throw(reason),
        Err(error) => Turn::Throw(caught_value(vm, &error)),
    }
}

/// Runs the function until it waits for a pending `await` or ends, which settles `promise`.
/// The caller has opened a root frame that holds both objects and `input`.
fn run(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: ObjectId,
    promise: ObjectId,
    mut input: Result<Value, Value>,
    guarded: bool,
) {
    loop {
        match take_turn(vm, host, frame, input, guarded) {
            Turn::Await(value) => {
                let reaction = Reaction::Await { frame, promise };
                let Err(error) = await_value(vm, host, value, reaction) else {
                    return;
                };
                let reason = caught_value(vm, &error);
                vm.root_temp(reason);
                input = Err(reason);
            }
            Turn::Return(value) => {
                vm.root_temp(value);
                return resolve_promise(vm, host, promise, value);
            }
            Turn::Throw(reason) => return reject_promise(vm, host, promise, reason),
        }
    }
}

/// Continues a function whose awaited promise settled. The job that calls this has opened
/// a root frame that holds everything in its reaction.
pub(crate) fn resume_async_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: ObjectId,
    promise: ObjectId,
    outcome: Result<Value, Value>,
) {
    run(vm, host, frame, promise, outcome, false);
}

/// Calls an async function: runs it to its first `await` and returns its promise.
/// Only running out of stack fails here, since every other error rejects the promise.
pub(crate) fn call_async_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(guard) = crate::vm::NativeCallGuard::enter(vm) else {
        return Err(JsError::new(
            ErrorKind::RangeError,
            crate::vm::call::ERR_MAX_STACK,
        ));
    };
    let vm = &mut *guard.vm;
    let header = vm.heap.header(closure);
    let data = vm.heap.closures.get_raw(header.payload as u32);
    let Some(chunk) = data.and_then(|data| data.chunk) else {
        let message = "closure has no chunk";
        return Err(JsError::new(ErrorKind::InternalError, message));
    };
    let mut regs = vec![Value::UNDEFINED; chunk_max_regs(vm, chunk).max(args.len() + 1)];
    regs[0] = this;
    regs[1..=args.len()].copy_from_slice(args);
    let argc = args.len().min(usize::from(u16::MAX)) as u16;
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(closure));
        for &value in &regs[..=args.len()] {
            vm.root_temp(value);
        }
        let promise = new_promise(vm);
        let result = Value::from_object(promise);
        vm.root_temp(result);
        let start = GeneratorState::SuspendedStart;
        let frame = create_generator(vm, closure, argc, empty_meta(0), start, &regs, None)?;
        vm.root_temp(frame);
        if let Some(frame) = frame.as_object() {
            run(vm, host, frame, promise, Ok(Value::UNDEFINED), true);
        }
        Ok(result)
    })
}
