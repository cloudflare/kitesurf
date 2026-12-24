// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `then`, and what its reactions do once their promise has settled. An `await` is one more
//! kind of reaction, which resumes a frame where the others call a handler.

use crate::builtins::{Host, R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, Reaction, ReactionTarget};
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, caught_value, get_property, is_callable, resume_async_fn, resume_async_generator};

use super::jobs::{Job, enqueue};
use super::{combinators, protocol, state};

#[inline]
fn handler(vm: &Vm, args: &[Value], index: usize) -> Option<ObjectId> {
    let value = arg(args, index);
    value.as_object().filter(|_| is_callable(vm, value))
}

fn plain_then(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    on_fulfilled: Option<ObjectId>,
    on_rejected: Option<ObjectId>,
) -> Value {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(promise));
    if let Some(handler) = on_fulfilled {
        vm.root_temp(Value::from_object(handler));
    }
    if let Some(handler) = on_rejected {
        vm.root_temp(Value::from_object(handler));
    }
    let derived = state::new_promise(vm);
    vm.root_temp(Value::from_object(derived));
    let reaction = Reaction::Handlers {
        on_fulfilled,
        on_rejected,
        target: ReactionTarget::Promise(derived),
    };
    state::react_to(vm, host, promise, reaction);
    vm.exit_roots(base);
    Value::from_object(derived)
}

/// The plain fast path for a promise whose `then` and constructor are the originals.
pub(super) fn then_plain(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    args: &[Value],
) -> R<Value> {
    Ok(plain_then(
        vm,
        host,
        promise,
        handler(vm, args, 0),
        handler(vm, args, 1),
    ))
}

pub(super) fn promise_then(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    if let Some(id) = this.as_object() {
        if protocol::is_plain(vm, id) {
            return then_plain(vm, host, id, args);
        }
        match vm.heap.kind_of(id) {
            ObjectKind::Promise => return promise_then_slow(vm, host, this, args, id),
            // Resolving with a host promise finds this `then` on the shared prototype, so it
            // has to subscribe through the host: only the host knows its own promise state.
            ObjectKind::Host => {
                if let Some(result) = host.host_call_builtin(vm, "Promise", "then", this, args) {
                    return result;
                }
            }
            _ => {}
        }
    }
    Err(err(
        ErrorKind::TypeError,
        "Promise.prototype.then called on non-promise",
    ))
}

#[inline(never)]
#[optimize(size)]
fn promise_then_slow(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
    promise: ObjectId,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &value in args {
            vm.root_temp(value);
        }
        let ctor = protocol::species_constructor(vm, host, this)?;
        let capability = protocol::new_capability(vm, host, ctor)?;
        let reaction = Reaction::Handlers {
            on_fulfilled: handler(vm, args, 0),
            on_rejected: handler(vm, args, 1),
            target: capability.target,
        };
        state::react_to(vm, host, promise, reaction);
        Ok(capability.promise)
    })
}

/// Subscribes to `operand`, a promise that `resolve_intrinsic` returned or a primitive value.
/// Nobody could observe the promise of a primitive, so that only takes its turn in the queue.
pub(crate) fn wait_for(vm: &mut Vm, host: Host<'_>, operand: Value, reaction: Reaction) {
    match state::promise_id(vm, operand) {
        Some(promise) => state::react_to(vm, host, promise, reaction),
        None => enqueue(vm, host, Job::react(reaction, Ok(operand))),
    }
}

/// Subscribes an `await` to `value`. An error comes from a `constructor` or `then` that the
/// page defined, and then nothing waits.
pub(crate) fn await_value(vm: &mut Vm, host: Host<'_>, value: Value, reaction: Reaction) -> R<()> {
    if !value.is_object() {
        wait_for(vm, host, value, reaction);
        return Ok(());
    }
    with_roots(vm, |vm| {
        vm.root_temp(value);
        reaction.visit(&mut |value| vm.root_temp(value));
        if let Some(promise) = state::promise_id(vm, value)
            && protocol::is_plain(vm, promise)
        {
            state::react_to(vm, host, promise, reaction);
            return Ok(());
        }
        let operand = resolve_intrinsic(vm, host, value)?;
        wait_for(vm, host, operand, reaction);
        Ok(())
    })
}

/// `PromiseResolve(%Promise%, value)`, for engine code that must not see a `Promise` that
/// the page replaced. The caller has opened a root frame that holds `value`.
#[inline]
pub(crate) fn resolve_intrinsic(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    if let Some(id) = state::promise_id(vm, value)
        && protocol::is_plain(vm, id)
    {
        return Ok(value);
    }
    let ctor = protocol::object_value(vm.intrinsics.promise.ctor);
    protocol::promise_resolve(vm, host, ctor, value)
}

/// Runs a reaction whose promise settled with `outcome`. The job that owns the reaction has
/// opened a root frame that holds everything in it.
pub(super) fn run(
    vm: &mut Vm,
    host: Host<'_>,
    reaction: Reaction,
    outcome: Result<Value, Value>,
    guarded: bool,
) -> R<()> {
    match reaction {
        Reaction::Handlers {
            on_fulfilled,
            on_rejected,
            target,
        } => {
            let (handler, value) = match outcome {
                Ok(value) => (on_fulfilled, value),
                Err(reason) => (on_rejected, reason),
            };
            let outcome = match handler {
                Some(handler) => {
                    crate::vm::call_reaction_handler(vm, host, handler, value, guarded)
                }
                None => outcome,
            };
            let reason = match outcome {
                Ok(value) => {
                    if value.is_gc_managed() {
                        vm.root_temp(value);
                    }
                    match protocol::settle_target(vm, host, target, Ok(value)) {
                        Ok(()) => return Ok(()),
                        Err(error) => caught_value(vm, &error),
                    }
                }
                Err(reason) => reason,
            };
            if reason.is_gc_managed() {
                vm.root_temp(reason);
            }
            protocol::settle_target(vm, host, target, Err(reason))
        }
        Reaction::Adopt(promise) => {
            match outcome {
                Ok(value) => state::resolve_promise(vm, host, promise, value),
                Err(reason) => state::reject_promise(vm, host, promise, reason),
            }
            Ok(())
        }
        Reaction::Await { frame, promise } => {
            resume_async_fn(vm, host, frame, promise, outcome);
            Ok(())
        }
        Reaction::AsyncGenerator { generator, stage } => {
            resume_async_generator(vm, host, generator, stage, outcome);
            Ok(())
        }
        Reaction::Element { combinator, index } => {
            combinators::finish_element(vm, host, combinator, index, outcome);
            Ok(())
        }
    }
}

/// The job behind resolving a promise with a thenable. A plain promise can hand its outcome
/// over directly, in the same turn in which calling its `then` would have subscribed.
pub(super) fn call_then(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    thenable: ObjectId,
    then: ObjectId,
) {
    if vm.intrinsics.promise.then == Some(then) && protocol::is_plain(vm, thenable) {
        return state::react_to(vm, host, thenable, Reaction::Adopt(promise));
    }
    let [then, receiver] = [then, thenable].map(Value::from_object);
    state::call_with_resolving_functions(vm, host, promise, then, receiver);
}

pub(super) fn promise_catch(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    if let Some(promise) = this.as_object()
        && protocol::is_plain(vm, promise)
    {
        return Ok(plain_then(vm, host, promise, None, handler(vm, args, 0)));
    }
    with_roots(vm, |vm| {
        let on_rejected = arg(args, 0);
        vm.root_temp(this);
        vm.root_temp(on_rejected);
        protocol::invoke_then(vm, host, this, &[Value::UNDEFINED, on_rejected])
    })
}

#[optimize(size)]
pub(super) fn promise_finally(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if !this.is_object() {
        return Err(err(
            ErrorKind::TypeError,
            "Promise.prototype.finally called on a non-object",
        ));
    }
    with_roots(vm, |vm| {
        let on_finally = arg(args, 0);
        vm.root_temp(this);
        vm.root_temp(on_finally);
        let ctor = protocol::species_constructor(vm, host, this)?;
        let handlers = super::functions::finally_handlers(vm, on_finally, ctor);
        protocol::invoke_then(vm, host, this, &handlers)
    })
}

/// For the parts of async iteration that are still JavaScript: reads the functions out of a
/// `withResolvers` object and passes them to a reaction, without a promise that nobody uses.
#[optimize(size)]
pub(super) fn react_for_prelude(vm: &mut Vm, host: Host<'_>, _: Value, args: &[Value]) -> R<Value> {
    let Some(promise) = state::promise_id(vm, arg(args, 0)) else {
        return Err(err(ErrorKind::TypeError, "not a promise"));
    };
    with_roots(vm, |vm| {
        for &value in args {
            vm.root_temp(value);
        }
        let mut functions = [Value::UNDEFINED; 2];
        for (slot, name) in functions.iter_mut().zip(["resolve", "reject"]) {
            let atom = vm.atoms.intern(name);
            *slot = get_property(vm, host, arg(args, 3), atom)?;
        }
        let [resolve, reject] = functions;
        let reaction = Reaction::Handlers {
            on_fulfilled: handler(vm, args, 1),
            on_rejected: handler(vm, args, 2),
            target: ReactionTarget::functions(resolve, reject),
        };
        state::react_to(vm, host, promise, reaction);
        Ok(Value::UNDEFINED)
    })
}
