// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Promise objects and their settlement. Errors become rejections in here, so settling a
//! promise cannot fail and callers do not have to decide where a throwing `then` belongs.

use crate::builtins::number::{is_construct_call, new_target_prototype};
use crate::builtins::{Host, R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::heap::promise::Reactions;
use crate::heap::{
    ArenaMut, NativeSlots, ObjHeader, ObjectKind, Phase, PromiseData, PromiseState, Reaction,
    SlabClass,
};
use crate::host::RejectionOp;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, caught_value, is_callable};

use super::jobs::{Job, enqueue};
use super::{functions, protocol};

#[inline]
pub(super) fn promise_id(vm: &Vm, value: Value) -> Option<ObjectId> {
    value
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Promise)
}

#[inline]
fn data(vm: &Vm, promise: ObjectId) -> Option<&PromiseData> {
    let (kind, index) = vm.heap.kind_payload_of(promise);
    if kind != ObjectKind::Promise {
        return None;
    }
    vm.heap.promises.get_raw(index)
}

/// Reactions are the only buffer of a promise. Their size is counted when the guard that
/// this returns is dropped, so no caller may keep it while it queues a job.
/// The callers only change flags, so no write is recorded and no reference is added.
fn data_mut(vm: &mut Vm, promise: ObjectId) -> Option<ArenaMut<'_, PromiseData>> {
    let (kind, index) = vm.heap.kind_payload_of(promise);
    if kind != ObjectKind::Promise {
        return None;
    }
    vm.heap.promises.get_raw_mut_removing(index)
}

impl Vm {
    /// The state and result of a promise of this realm, for embedders. Promises of the
    /// embedder itself are host objects and answer `None`.
    pub fn promise_state(&self, value: Value) -> Option<(PromiseState, Value)> {
        data(self, value.as_object()?).map(PromiseData::outcome)
    }
}

/// The caller keeps anything that `phase` refers to alive.
pub(super) fn alloc_promise_with(vm: &mut Vm, proto: Option<ObjectId>, phase: Phase) -> ObjectId {
    let data = PromiseData {
        phase,
        handled: false,
        reported: false,
        uses: 0,
    };
    let index = vm.heap.promises.alloc_raw(data);
    let mut header = ObjHeader::new(ObjectKind::Promise);
    header.proto = proto;
    header.payload = u64::from(index);
    vm.rooted_alloc_object(SlabClass::Class0, header)
}

fn alloc_promise(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    alloc_promise_with(vm, proto, Phase::default())
}

pub(crate) fn new_promise(vm: &mut Vm) -> ObjectId {
    alloc_promise(vm, vm.intrinsics.promise.proto)
}

pub(crate) fn new_fulfilled_promise(vm: &mut Vm, value: Value) -> ObjectId {
    if value.is_gc_managed() {
        let base = vm.enter_roots();
        vm.root_temp(value);
        let id = alloc_promise_with(vm, vm.intrinsics.promise.proto, Phase::Fulfilled(value));
        vm.exit_roots(base);
        return id;
    }
    alloc_promise_with(vm, vm.intrinsics.promise.proto, Phase::Fulfilled(value))
}

pub(crate) fn new_resolved_promise(vm: &mut Vm, host: Host<'_>, value: Value) -> ObjectId {
    if !value.is_object() {
        return new_fulfilled_promise(vm, value);
    }
    if let Some(id) = value.as_object()
        && crate::vm::lookup_data(vm, id, vm.atom_then).is_some_and(|then| !then.is_object())
    {
        return new_fulfilled_promise(vm, value);
    }
    let base = vm.enter_roots();
    vm.root_temp(value);
    let promise = new_promise(vm);
    vm.root_temp(Value::from_object(promise));
    resolve_promise(vm, host, promise, value);
    vm.exit_roots(base);
    promise
}

#[optimize(size)]
pub(crate) fn new_rejected_promise_deferred(vm: &mut Vm, reason: Value) -> ObjectId {
    if reason.is_gc_managed() {
        let base = vm.enter_roots();
        vm.root_temp(reason);
        let id = alloc_promise_with(vm, vm.intrinsics.promise.proto, Phase::Rejected(reason));
        vm.exit_roots(base);
        return id;
    }
    alloc_promise_with(vm, vm.intrinsics.promise.proto, Phase::Rejected(reason))
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(crate) fn report_deferred_rejection(vm: &mut Vm, host: Host<'_>, promise: ObjectId) {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(promise));
    enqueue(vm, host, Job::report_rejection(promise));
    vm.exit_roots(base);
}

fn settle(vm: &mut Vm, host: Host<'_>, promise: ObjectId, outcome: Result<Value, Value>) {
    let (kind, index) = vm.heap.kind_payload_of(promise);
    if kind != ObjectKind::Promise {
        return;
    }
    let Some(mut data) = vm.heap.promises.get_raw_mut_removing(index) else {
        return;
    };
    let Phase::Pending(reactions) = &mut data.phase else {
        return;
    };
    let reactions = core::mem::take(reactions);
    let (phase, result, is_unhandled) = match outcome {
        Ok(value) => (Phase::Fulfilled(value), value, false),
        Err(reason) => (Phase::Rejected(reason), reason, !data.handled),
    };
    data.phase = phase;
    drop(data);
    if result.is_gc_managed() {
        vm.heap.promises.note_write(index);
    }
    if is_unhandled {
        report_unhandled(vm, host, promise);
    }
    for &reaction in reactions.as_slice() {
        enqueue(vm, host, Job::react(reaction, outcome));
    }
}

pub(crate) fn reject_promise(vm: &mut Vm, host: Host<'_>, promise: ObjectId, reason: Value) {
    settle(vm, host, promise, Err(reason));
}

/// The caller keeps `promise` and `resolution` alive: reading `then` can run page code,
/// which can collect.
pub(crate) fn resolve_promise(vm: &mut Vm, host: Host<'_>, promise: ObjectId, resolution: Value) {
    let Some(target) = resolution.as_object() else {
        return settle(vm, host, promise, Ok(resolution));
    };
    if target == promise {
        let error = err(ErrorKind::TypeError, "Chaining cycle detected for promise");
        let reason = caught_value(vm, &error);
        return reject_promise(vm, host, promise, reason);
    }
    if protocol::is_plain(vm, target)
        && let Some(then) = vm.intrinsics.promise.then
    {
        enqueue(vm, host, Job::call_then(promise, target, then));
        return;
    }
    let then = match protocol::get_then(vm, host, resolution) {
        Ok(then) => then,
        Err(error) => {
            let reason = caught_value(vm, &error);
            return reject_promise(vm, host, promise, reason);
        }
    };
    let Some(then) = then.as_object().filter(|_| is_callable(vm, then)) else {
        return settle(vm, host, promise, Ok(resolution));
    };
    enqueue(vm, host, Job::call_then(promise, target, then));
}

/// `PerformPromiseThen`. The caller keeps `promise` and what `reaction` refers to alive,
/// because telling the host about a handler can run host code.
pub(super) fn react_to(vm: &mut Vm, host: Host<'_>, promise: ObjectId, reaction: Reaction) {
    let (kind, index) = vm.heap.kind_payload_of(promise);
    if kind != ObjectKind::Promise {
        return;
    }
    let Some(mut data) = vm.heap.promises.get_raw_mut_removing(index) else {
        return;
    };
    data.handled = true;
    let outcome = match &mut data.phase {
        Phase::Pending(reactions) => {
            if matches!(reactions, Reactions::None) {
                *reactions = Reactions::One(reaction);
            } else {
                add_reaction(reactions, reaction);
            }
            drop(data);
            vm.heap.promises.note_write(index);
            return;
        }
        Phase::Fulfilled(value) => Ok(*value),
        Phase::Rejected(reason) => Err(*reason),
    };
    let was_reported = core::mem::take(&mut data.reported);
    drop(data);
    if was_reported {
        report_handled(vm, host, promise);
    }
    enqueue(vm, host, Job::react(reaction, outcome));
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn add_reaction(reactions: &mut Reactions, reaction: Reaction) {
    reactions.push(reaction);
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn report_handled(vm: &mut Vm, host: Host<'_>, promise: ObjectId) {
    host.on_promise_rejection(vm, promise, RejectionOp::Handle);
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn report_unhandled(vm: &mut Vm, host: Host<'_>, promise: ObjectId) {
    enqueue(vm, host, Job::report_rejection(promise));
}

/// Whether the host still has to hear about this rejection; asking marks it as reported.
/// A handler can arrive between the rejection and the job that wants to report it.
#[optimize(size)]
pub(super) fn note_unhandled(vm: &mut Vm, promise: ObjectId) -> bool {
    data_mut(vm, promise).is_some_and(|mut data| {
        let is_rejected = matches!(data.phase, Phase::Rejected(_));
        let unhandled = is_rejected && !data.handled && !data.reported;
        data.reported |= unhandled;
        unhandled
    })
}

fn resolving_functions_at(vm: &mut Vm, promise: ObjectId, uses: u32) -> (Value, Value) {
    let [resolve, reject] = [false, true].map(|rejects| {
        let slots = NativeSlots::Resolving {
            promise,
            uses,
            rejects,
        };
        let function = functions::alloc(vm, slots, 1);
        vm.root_temp(function);
        function
    });
    (resolve, reject)
}

/// Creates the pair that an executor or a thenable gets, and leaves both rooted.
/// The caller has opened a root frame that holds `promise`.
pub(super) fn resolving_functions(vm: &mut Vm, promise: ObjectId) -> (Value, Value) {
    let uses = data(vm, promise).map_or(0, |data| data.uses);
    resolving_functions_at(vm, promise, uses)
}

/// Uses up the pair that was created at `uses`. False means that one of the two already
/// ran, so the call that asks has no effect.
pub(super) fn use_resolving_functions(vm: &mut Vm, promise: ObjectId, uses: u32) -> bool {
    match data_mut(vm, promise) {
        Some(mut data) if data.uses == uses => {
            data.uses = uses.wrapping_add(1);
            true
        }
        _ => false,
    }
}

/// Calls page code that receives resolving functions. Its error rejects the promise unless
/// it used one of the functions before it threw.
pub(super) fn call_with_resolving_functions(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    callee: Value,
    this: Value,
) {
    let uses = data(vm, promise).map_or(0, |data| data.uses);
    let (resolve, reject) = resolving_functions_at(vm, promise, uses);
    let Err(error) = vm.call_value(callee, this, &[resolve, reject], host) else {
        return;
    };
    let reason = caught_value(vm, &error);
    if use_resolving_functions(vm, promise, uses) {
        reject_promise(vm, host, promise, reason);
    }
}

pub(super) fn promise_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    if !is_construct_call(vm, this, promise_ctor) {
        let message = "Promise constructor cannot be invoked without 'new'";
        return Err(err(ErrorKind::TypeError, message));
    }
    let executor = arg(args, 0);
    if !is_callable(vm, executor) {
        return Err(err(
            ErrorKind::TypeError,
            &format!(
                "Promise resolver {} is not a function",
                crate::builtins::describe::value_text(vm, executor)
            ),
        ));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(executor);
        let proto = new_target_prototype(vm, host, this, vm.intrinsics.promise.proto)?;
        if let Some(proto) = proto {
            vm.root_temp(Value::from_object(proto));
        }
        let promise = alloc_promise(vm, proto);
        let value = Value::from_object(promise);
        vm.root_temp(value);
        call_with_resolving_functions(vm, host, promise, executor, Value::UNDEFINED);
        Ok(value)
    })
}
