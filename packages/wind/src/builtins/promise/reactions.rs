// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `then`, and what its reactions do once their promise has settled. An `await` is one more
//! kind of reaction, which resumes a frame where the others call a handler.

use crate::builtins::{Host, R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::heap::promise::{
    PROMISE_INLINE_FINALLY, PROMISE_INLINE_FULFILLED, PROMISE_INLINE_PENDING,
    PROMISE_INLINE_THEN_FULFILL, PROMISE_INLINE_THEN_REJECT,
};
use crate::heap::{FLAG_CLEAN, NativeSlots, ObjectKind, Reaction, ReactionTarget};
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, caught_value, get_property, is_callable, resume_async_fn, resume_async_generator};

use super::jobs::{Job, enqueue};
use super::{combinators, protocol, state};

fn handler(vm: &Vm, args: &[Value], index: usize) -> Option<ObjectId> {
    let value = arg(args, index);
    value.as_object().filter(|_| is_callable(vm, value))
}

#[inline(always)]
fn callable_id(vm: &Vm, value: Value) -> Option<ObjectId> {
    value.as_object().filter(|_| is_callable(vm, value))
}

/// `Promise.prototype.then` and `catch` shortcut for a plain promise receiver.
/// Returns `Value::EMPTY` when the general capability path is needed.
#[inline(always)]
pub(super) fn then_shortcut(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    first: Value,
    second: Value,
    is_catch: bool,
) -> Value {
    let Some(promise) = this.as_object() else {
        return Value::EMPTY;
    };
    if !protocol::is_plain(vm, promise) {
        return Value::EMPTY;
    }
    let (on_fulfilled, on_rejected) = if is_catch {
        (None, callable_id(vm, first))
    } else {
        (callable_id(vm, first), callable_id(vm, second))
    };
    let derived = state::new_promise(vm);
    let idx = promise.raw() as usize + 1;
    if let Some(&[payload, word]) = vm.heap.cells.get(idx)
        && ((word >> 16) & 0xFF) as u8 == ObjectKind::Promise.as_u8()
    {
        let tag = (word >> 32) as u32;
        if tag == PROMISE_INLINE_FULFILLED {
            let reaction = if on_fulfilled.is_some() {
                Reaction::Handlers {
                    on_fulfilled,
                    on_rejected: None,
                    target: ReactionTarget::Promise(derived),
                }
            } else {
                Reaction::Adopt(derived)
            };
            enqueue(
                vm,
                host,
                Job::react(reaction, Ok(Value::from_bits(payload))),
            );
            return Value::from_object(derived);
        }
        if tag == PROMISE_INLINE_PENDING {
            let encoded = match (on_fulfilled, on_rejected) {
                (on_fulfilled, None) => Some((
                    PROMISE_INLINE_THEN_FULFILL,
                    u64::from(on_fulfilled.map_or(0, ObjectId::raw))
                        | (u64::from(derived.raw()) << 32),
                )),
                (None, Some(on_rejected)) => Some((
                    PROMISE_INLINE_THEN_REJECT,
                    u64::from(on_rejected.raw()) | (u64::from(derived.raw()) << 32),
                )),
                _ => None,
            };
            if let Some((new_tag, new_payload)) = encoded {
                if word & u64::from(FLAG_CLEAN) != 0 {
                    vm.heap.record_write(promise);
                }
                let new_word =
                    (word & 0xFFFF_FFFF & !u64::from(FLAG_CLEAN)) | (u64::from(new_tag) << 32);
                if let Some(cell) = vm.heap.cells.get_mut(idx) {
                    *cell = [new_payload, new_word];
                }
                return Value::from_object(derived);
            }
        }
    }
    let base = vm.heap.roots.len();
    vm.root_temp(Value::from_object(derived));
    state::react_to(
        vm,
        host,
        promise,
        Reaction::Handlers {
            on_fulfilled,
            on_rejected,
            target: ReactionTarget::Promise(derived),
        },
    );
    vm.heap.roots.truncate(base);
    Value::from_object(derived)
}

/// `Promise.prototype.finally` shortcut for a plain promise and a callable handler.
/// Returns `Value::EMPTY` so non-plain or non-callable calls use the general path.
pub(super) fn finally_shortcut(vm: &mut Vm, host: Host<'_>, this: Value, first: Value) -> Value {
    let Some(promise) = this.as_object() else {
        return Value::EMPTY;
    };
    if !protocol::is_plain(vm, promise) {
        return Value::EMPTY;
    }
    let Some(on_finally) = callable_id(vm, first) else {
        return Value::EMPTY;
    };
    let derived = state::new_promise(vm);
    let idx = promise.raw() as usize + 1;
    if let Some(&[payload, word]) = vm.heap.cells.get(idx)
        && ((word >> 16) & 0xFF) as u8 == ObjectKind::Promise.as_u8()
    {
        let tag = (word >> 32) as u32;
        if tag == PROMISE_INLINE_FULFILLED {
            enqueue(
                vm,
                host,
                Job::react(
                    Reaction::Finally {
                        on_finally,
                        derived,
                    },
                    Ok(Value::from_bits(payload)),
                ),
            );
            return Value::from_object(derived);
        }
        if tag == PROMISE_INLINE_PENDING {
            if word & u64::from(FLAG_CLEAN) != 0 {
                vm.heap.record_write(promise);
            }
            let new_payload = u64::from(on_finally.raw()) | (u64::from(derived.raw()) << 32);
            let new_word = (word & 0xFFFF_FFFF & !u64::from(FLAG_CLEAN))
                | (u64::from(PROMISE_INLINE_FINALLY) << 32);
            if let Some(cell) = vm.heap.cells.get_mut(idx) {
                *cell = [new_payload, new_word];
            }
            return Value::from_object(derived);
        }
    }
    let base = vm.heap.roots.len();
    vm.root_temp(Value::from_object(derived));
    state::react_to(
        vm,
        host,
        promise,
        Reaction::Finally {
            on_finally,
            derived,
        },
    );
    vm.heap.roots.truncate(base);
    Value::from_object(derived)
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

pub(super) fn promise_then(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let Some(promise) = state::promise_id(vm, this) else {
        // Resolving with a host promise finds this `then` on the shared prototype, so it has
        // to subscribe through the host: only the host can read the state of its own promise.
        let host_promise = this
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Host);
        let result =
            host_promise.and_then(|_| host.host_call_builtin(vm, "Promise", "then", this, args));
        return match result {
            Some(result) => result,
            None => Err(err(
                ErrorKind::TypeError,
                "Promise.prototype.then called on non-promise",
            )),
        };
    };
    if protocol::is_plain(vm, promise) {
        return Ok(plain_then(
            vm,
            host,
            promise,
            handler(vm, args, 0),
            handler(vm, args, 1),
        ));
    }
    promise_then_slow(vm, host, this, args, promise)
}

#[inline(never)]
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

/// Enqueues a settled reaction job without allocating an intermediate promise.
/// Direct `for await` steps use this to deliver values, exhaustion, or rejections.
#[inline(always)]
pub(crate) fn enqueue_reaction(
    vm: &mut Vm,
    host: Host<'_>,
    reaction: Reaction,
    outcome: Result<Value, Value>,
) {
    enqueue(vm, host, Job::react(reaction, outcome));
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
        let operand = resolve_intrinsic(vm, host, value)?;
        wait_for(vm, host, operand, reaction);
        Ok(())
    })
}

/// `PromiseResolve(%Promise%, value)`, for engine code that must not see a `Promise` that
/// the page replaced. The caller has opened a root frame that holds `value`.
pub(crate) fn resolve_intrinsic(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    let ctor = protocol::object_value(vm.intrinsics.promise.ctor);
    protocol::promise_resolve(vm, host, ctor, value)
}

/// Runs a reaction whose promise settled with `outcome`. The job that owns the reaction has
/// opened a root frame that holds everything in it.
#[cold]
#[inline(never)]
fn settle_target_slow(
    vm: &mut Vm,
    host: Host<'_>,
    target: ReactionTarget,
    outcome: Result<Value, Value>,
) -> R<()> {
    match outcome {
        Ok(value) => {
            vm.root_temp(value);
            match protocol::settle_target(vm, host, target, Ok(value)) {
                Ok(()) => Ok(()),
                Err(error) => {
                    let reason = caught_value(vm, &error);
                    vm.root_temp(reason);
                    protocol::settle_target(vm, host, target, Err(reason))
                }
            }
        }
        Err(reason) => {
            vm.root_temp(reason);
            protocol::settle_target(vm, host, target, Err(reason))
        }
    }
}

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
            if let Some(error) = vm.terminated_error() {
                return Err(error);
            }
            match (target, outcome) {
                (ReactionTarget::Nothing, _) => Ok(()),
                (ReactionTarget::Promise(derived), Ok(value)) => {
                    if !value.is_object() {
                        state::settle_fulfilled(vm, host, derived, value);
                        return Ok(());
                    }
                    if let Some(id) = value.as_object()
                        && id != derived
                        && let Some(then) = protocol::plain_then(vm, id)
                        && let Some(then_id) = then.as_object()
                    {
                        vm.root_temp(value);
                        enqueue(vm, host, Job::call_then(derived, id, then_id));
                        return Ok(());
                    }
                    vm.root_temp(value);
                    state::resolve_promise(vm, host, derived, value);
                    Ok(())
                }
                (ReactionTarget::Promise(derived), Err(reason)) => {
                    if reason.is_gc_managed() {
                        vm.root_temp(reason);
                    }
                    state::reject_promise(vm, host, derived, reason);
                    Ok(())
                }
                (ReactionTarget::Functions { .. }, outcome) => {
                    settle_target_slow(vm, host, target, outcome)
                }
            }
        }
        Reaction::Adopt(promise) => {
            match outcome {
                Ok(value) => state::resolve_promise(vm, host, promise, value),
                Err(reason) => state::reject_promise(vm, host, promise, reason),
            }
            Ok(())
        }
        Reaction::Await { frame, promise } => {
            let (rejected, result) = match outcome {
                Ok(value) => (false, value),
                Err(reason) => (true, reason),
            };
            let _ = resume_async_fn(vm, host, frame, promise, rejected, result, guarded, 0);
            Ok(())
        }
        Reaction::AsyncGenerator { generator, stage } => {
            resume_async_generator(vm, host, generator, stage, outcome, guarded);
            Ok(())
        }
        Reaction::Element { combinator, index } => {
            combinators::finish_element(vm, host, combinator, index, outcome);
            Ok(())
        }
        Reaction::Finally {
            on_finally,
            derived,
        } => {
            let handler_outcome =
                crate::vm::call_reaction_handler_zero(vm, host, on_finally, guarded);
            if let Some(error) = vm.terminated_error() {
                return Err(error);
            }
            match handler_outcome {
                Err(reason) => {
                    if reason.is_gc_managed() {
                        vm.root_temp(reason);
                    }
                    state::reject_promise(vm, host, derived, reason);
                }
                Ok(res) => {
                    if !res.is_object() && protocol::protocol_is_intact(vm) {
                        enqueue(vm, host, Job::react(Reaction::DelayAdopt(derived), outcome));
                    } else {
                        finish_finally_slow(
                            vm,
                            host,
                            derived,
                            res,
                            outcome.is_err(),
                            match outcome {
                                Ok(v) | Err(v) => v,
                            },
                        );
                    }
                }
            }
            Ok(())
        }
        Reaction::DelayAdopt(derived) => {
            if protocol::protocol_is_intact(vm) {
                enqueue(vm, host, Job::react(Reaction::Adopt(derived), outcome));
            } else {
                delay_adopt_slow(
                    vm,
                    host,
                    derived,
                    outcome.is_err(),
                    match outcome {
                        Ok(v) | Err(v) => v,
                    },
                );
            }
            Ok(())
        }
    }
}

/// The job behind resolving a promise with a thenable. A plain promise can hand its outcome
/// over directly, in the same turn in which calling its `then` would have subscribed.
#[inline(always)]
pub(super) fn call_then(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    thenable: ObjectId,
    then: ObjectId,
) {
    if protocol::plain_then(vm, thenable) == Some(Value::from_object(then)) {
        state::react_to(vm, host, thenable, Reaction::Adopt(promise));
        return;
    }
    call_then_slow(vm, host, promise, thenable, then);
}

#[cold]
#[inline(never)]
pub(super) fn call_then_slow(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    thenable: ObjectId,
    then: ObjectId,
) {
    state::call_with_resolving_functions(
        vm,
        host,
        promise,
        Value::from_object(then),
        Value::from_object(thenable),
    );
}

#[cold]
#[inline(never)]
pub(super) fn finish_finally_slow(
    vm: &mut Vm,
    host: Host<'_>,
    derived: ObjectId,
    result_val: Value,
    rejected: bool,
    original: Value,
) {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(derived));
    vm.root_temp(result_val);
    vm.root_temp(original);
    let ctor = protocol::object_value(vm.intrinsics.promise.ctor);
    let pass_on = super::functions::alloc(
        vm,
        NativeSlots::Outcome {
            value: original,
            throws: rejected,
        },
        0,
    );
    vm.root_temp(pass_on);
    let result = protocol::promise_resolve(vm, host, ctor, result_val).and_then(|resolved| {
        vm.root_temp(resolved);
        protocol::invoke_then(vm, host, resolved, &[pass_on])
    });
    match result {
        Ok(val) => {
            vm.root_temp(val);
            state::resolve_promise(vm, host, derived, val);
        }
        Err(error) => {
            if !vm.is_terminated() {
                let reason = crate::vm::caught_value(vm, &error);
                vm.root_temp(reason);
                state::reject_promise(vm, host, derived, reason);
            }
        }
    }
    vm.exit_roots(base);
}

#[cold]
#[inline(never)]
pub(super) fn delay_adopt_slow(
    vm: &mut Vm,
    host: Host<'_>,
    derived: ObjectId,
    rejected: bool,
    original: Value,
) {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(derived));
    vm.root_temp(original);
    let inner = if rejected {
        state::new_rejected_promise_deferred(vm, original)
    } else {
        state::new_fulfilled_promise(vm, original)
    };
    vm.root_temp(Value::from_object(inner));
    if let Some(then_id) = vm.intrinsics.promise.then {
        call_then_slow(vm, host, derived, inner, then_id);
    } else if rejected {
        state::reject_promise(vm, host, derived, original);
    } else {
        state::settle_fulfilled(vm, host, derived, original);
    }
    vm.exit_roots(base);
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
    if let Some(promise) = this.as_object()
        && protocol::is_plain(vm, promise)
        && let Some(on_finally) = callable_id(vm, arg(args, 0))
    {
        let base = vm.enter_roots();
        vm.root_temp(this);
        vm.root_temp(Value::from_object(on_finally));
        let derived = state::new_promise(vm);
        vm.root_temp(Value::from_object(derived));
        state::react_to(
            vm,
            host,
            promise,
            Reaction::Finally {
                on_finally,
                derived,
            },
        );
        vm.exit_roots(base);
        return Ok(Value::from_object(derived));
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
