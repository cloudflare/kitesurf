// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Promise objects and their settlement. Errors become rejections in here, so settling a
//! promise cannot fail and callers do not have to decide where a throwing `then` belongs.

use alloc::{format, vec};

use crate::builtins::number::{is_construct_call, new_target_prototype};
use crate::builtins::{Host, R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::heap::promise::{
    PROMISE_INLINE_FULFILLED, PROMISE_INLINE_PENDING, PROMISE_SPILLED, Reactions,
    decode_inline_reaction, encode_inline_reaction,
};
use crate::heap::{
    ArenaMut, FLAG_CLEAN, NativeSlots, ObjHeader, ObjectKind, Phase, PromiseData, PromiseState,
    Reaction, SlabClass,
};
use crate::host::RejectionOp;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, caught_value, is_callable};

use super::jobs::{Job, enqueue};
use super::{functions, protocol};

/// Checks whether `value` is a plain promise with an inline header tag on `promise_proto`.
/// Callers must verify `protocol::protocol_is_intact` once before scanning a batch.
#[inline(always)]
pub(super) fn is_inline_plain_promise(vm: &Vm, value: Value, promise_proto: ObjectId) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let index = id.raw() as usize;
    let Some([first, second]) = vm.heap.cells.get(index..index + 2) else {
        return false;
    };
    first[0] == u64::from(crate::value::ShapeId::EMPTY.0) | (u64::from(promise_proto.raw()) << 32)
        && ((second[1] >> 16) & 0xFF) as u8 == ObjectKind::Promise.as_u8()
        && crate::heap::promise::is_inline_tag((second[1] >> 32) as u32)
}

/// Whether a reaction on `value` settles its target at once, with a value that is no object.
/// A thenable outcome would leave the target waiting, and a later item of a race could take
/// it, which the resolving functions of the general path do not allow.
#[inline(always)]
pub(super) fn settles_with_primitive(vm: &Vm, value: Value, promise_proto: ObjectId) -> bool {
    let Some(id) = value.as_object() else {
        return true;
    };
    let index = id.raw() as usize;
    let Some([first, second]) = vm.heap.cells.get(index..index + 2) else {
        return false;
    };
    let shape_proto = u64::from(ShapeId::EMPTY.0) | (u64::from(promise_proto.raw()) << 32);
    let fulfilled = first[0] == shape_proto
        && ((second[1] >> 16) & 0xFF) as u8 == ObjectKind::Promise.as_u8()
        && (second[1] >> 32) as u32 == PROMISE_INLINE_FULFILLED;
    fulfilled && !Value::from_bits(second[0]).is_object()
}

/// Reads a settled plain promise's outcome and marks it handled, as subscribing would.
/// Pending promises and other values answer `None`.
pub(super) fn settled_outcome(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
) -> Option<Result<Value, Value>> {
    let &[payload, word] = vm.heap.cells.get(promise.raw() as usize + 1)?;
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
        return None;
    }
    let tag = (word >> 32) as u32;
    if tag == PROMISE_INLINE_FULFILLED {
        return Some(Ok(Value::from_bits(payload)));
    }
    if tag != PROMISE_SPILLED {
        return None;
    }
    let index = payload as u32;
    let (outcome, was_reported) = {
        let data = vm.heap.promises.slot_mut(index)?;
        let outcome = match &data.phase {
            Phase::Fulfilled(value) => Ok(*value),
            Phase::Rejected(reason) => Err(*reason),
            Phase::Pending(_) => return None,
        };
        data.handled = true;
        let was_reported = data.reported && matches!(&data.phase, Phase::Rejected(_));
        if was_reported {
            data.reported = false;
        }
        (outcome, was_reported)
    };
    vm.heap.promises.note_write(index);
    if was_reported {
        let _ = with_roots(vm, |vm| -> R<()> {
            vm.root_temp(Value::from_object(promise));
            if let Err(reason) = outcome {
                vm.root_temp(reason);
            }
            host.on_promise_rejection(vm, promise, RejectionOp::Handle);
            Ok(())
        });
    }
    Some(outcome)
}

pub(super) fn promise_id(vm: &Vm, value: Value) -> Option<ObjectId> {
    value
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Promise)
}

/// Reactions are the only buffer of a promise. Their size is counted when the guard that
/// this returns is dropped, so no caller may keep it while it queues a job.
fn data_mut(vm: &mut Vm, promise: ObjectId) -> Option<ArenaMut<'_, PromiseData>> {
    let &[payload, word] = vm.heap.cells.get(promise.raw() as usize + 1)?;
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8()
        || (word >> 32) as u32 != PROMISE_SPILLED
    {
        return None;
    }
    vm.heap.promises.get_raw_mut(payload as u32)
}

impl Vm {
    /// The state and result of a promise of this realm, for embedders. Promises of the
    /// embedder itself are host objects and answer `None`.
    pub fn promise_state(&self, value: Value) -> Option<(PromiseState, Value)> {
        let id = value.as_object()?;
        let header = self.heap.header(id);
        if header.kind != ObjectKind::Promise {
            return None;
        }
        match header.aux_u32 {
            PROMISE_SPILLED => self
                .heap
                .promises
                .get_raw(header.payload as u32)
                .map(PromiseData::outcome),
            PROMISE_INLINE_FULFILLED => {
                Some((PromiseState::Fulfilled, Value::from_bits(header.payload)))
            }
            _ => Some((PromiseState::Pending, Value::UNDEFINED)),
        }
    }
}

fn alloc_promise_with(vm: &mut Vm, proto: Option<ObjectId>, phase: Phase) -> ObjectId {
    let data = PromiseData {
        phase,
        handled: false,
        reported: false,
        uses: 0,
    };
    let index = vm.heap.promises.alloc_raw(data);
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap.alloc_class0_payload_fast(
            ObjectKind::Promise,
            proto,
            u64::from(index),
            PROMISE_SPILLED,
        )
    }
    #[cfg(feature = "gc_zeal")]
    {
        let mut header = ObjHeader::new(ObjectKind::Promise);
        header.proto = proto;
        header.payload = u64::from(index);
        vm.rooted_alloc_object(SlabClass::Class0, header)
    }
}

fn new_promise_with_proto(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Promise);
    header.proto = proto;
    header.aux_u32 = PROMISE_INLINE_PENDING;
    vm.rooted_alloc_object(SlabClass::Class0, header)
}

#[cfg_attr(not(feature = "gc_zeal"), inline(always))]
pub(crate) fn new_promise(vm: &mut Vm) -> ObjectId {
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap
            .alloc_inline_promise_fast(vm.intrinsics.promise.proto)
    }
    #[cfg(feature = "gc_zeal")]
    {
        let mut header = ObjHeader::new(ObjectKind::Promise);
        header.proto = vm.intrinsics.promise.proto;
        header.aux_u32 = PROMISE_INLINE_PENDING;
        vm.rooted_alloc_object(SlabClass::Class0, header)
    }
}

#[cfg_attr(not(feature = "gc_zeal"), inline(always))]
pub(crate) fn new_fulfilled_promise(vm: &mut Vm, value: Value) -> ObjectId {
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap.alloc_class0_payload_fast(
            ObjectKind::Promise,
            vm.intrinsics.promise.proto,
            value.to_bits(),
            PROMISE_INLINE_FULFILLED,
        )
    }
    #[cfg(feature = "gc_zeal")]
    {
        let mut header = ObjHeader::new(ObjectKind::Promise);
        header.proto = vm.intrinsics.promise.proto;
        header.payload = value.to_bits();
        header.aux_u32 = PROMISE_INLINE_FULFILLED;
        if value.is_gc_managed() {
            let base = vm.enter_roots();
            vm.root_temp(value);
            let id = vm.rooted_alloc_object(SlabClass::Class0, header);
            vm.exit_roots(base);
            return id;
        }
        vm.rooted_alloc_object(SlabClass::Class0, header)
    }
}

#[inline(always)]
pub(super) fn decode_fulfilled_inline_reaction(tag: u32, payload: u64) -> Option<Reaction> {
    if tag == crate::heap::promise::PROMISE_INLINE_THEN_REJECT {
        return ObjectId::from_raw((payload >> 32) as u32).map(Reaction::Adopt);
    }
    decode_inline_reaction(tag, payload)
}

#[inline(always)]
pub(crate) fn settle_fulfilled_inline(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    value: Value,
) {
    let idx = promise.raw() as usize + 1;
    let Some(&[payload, word]) = vm.heap.cells.get(idx) else {
        return;
    };
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
        return;
    }
    let tag = (word >> 32) as u32;
    if tag == PROMISE_INLINE_FULFILLED {
        return;
    }
    if tag != PROMISE_SPILLED {
        settle_inline_fulfilled(vm, host, promise, payload, word, value);
        return;
    }
    settle_fulfilled(vm, host, promise, value);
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
pub(crate) fn report_deferred_rejection(vm: &mut Vm, host: Host<'_>, promise: ObjectId) {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(promise));
    enqueue(vm, host, Job::report_rejection(promise));
    vm.exit_roots(base);
}

#[inline(always)]
fn reactions_bytes(reactions: &Reactions) -> usize {
    match reactions {
        Reactions::Many(list) => list.capacity() * size_of::<Reaction>(),
        _ => 0,
    }
}

// Spilling moves an inline promise into a fresh young arena slot, so a clean old cell
// must always be dirtied even when the stored value itself is not GC-managed.
#[cold]
#[inline(never)]
fn spill_promise(vm: &mut Vm, promise: ObjectId, word: u64, data: PromiseData) -> u32 {
    let index = vm.heap.promises.alloc_raw(data);
    if word & u64::from(FLAG_CLEAN) != 0 {
        vm.heap.record_write(promise);
    }
    let new_word = word & 0xFFFF_FFFF & !u64::from(FLAG_CLEAN);
    if let Some(cell) = vm.heap.cells.get_mut(promise.raw() as usize + 1) {
        *cell = [u64::from(index), new_word];
    }
    index
}

#[cold]
#[inline(never)]
fn settle_inline_reject(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    payload: u64,
    word: u64,
    reason: Value,
) {
    let tag = (word >> 32) as u32;
    let reaction = decode_inline_reaction(tag, payload);
    spill_promise(
        vm,
        promise,
        word,
        PromiseData {
            phase: Phase::Rejected(reason),
            handled: reaction.is_some(),
            reported: false,
            uses: 0,
        },
    );
    match reaction {
        Some(reaction) => enqueue(vm, host, Job::react(reaction, Err(reason))),
        None => enqueue(vm, host, Job::report_rejection(promise)),
    }
}

#[inline(always)]
fn settle_inline_fulfilled(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    payload: u64,
    word: u64,
    value: Value,
) {
    let tag = (word >> 32) as u32;
    let reaction = decode_fulfilled_inline_reaction(tag, payload);
    let mut new_word = (word & 0xFFFF_FFFF) | (u64::from(PROMISE_INLINE_FULFILLED) << 32);
    if value.is_gc_managed() && word & u64::from(FLAG_CLEAN) != 0 {
        vm.heap.record_write(promise);
        new_word &= !u64::from(FLAG_CLEAN);
    }
    if let Some(cell) = vm.heap.cells.get_mut(promise.raw() as usize + 1) {
        *cell = [value.to_bits(), new_word];
    }
    if let Some(reaction) = reaction {
        enqueue(vm, host, Job::react(reaction, Ok(value)));
    }
}

#[inline(always)]
fn settle_inline(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    payload: u64,
    word: u64,
    outcome: Result<Value, Value>,
) {
    match outcome {
        Ok(value) => settle_inline_fulfilled(vm, host, promise, payload, word, value),
        Err(reason) => settle_inline_reject(vm, host, promise, payload, word, reason),
    }
}

fn settle(vm: &mut Vm, host: Host<'_>, promise: ObjectId, outcome: Result<Value, Value>) {
    let Some(&[payload, word]) = vm.heap.cells.get(promise.raw() as usize + 1) else {
        return;
    };
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
        return;
    }
    let tag = (word >> 32) as u32;
    if tag == PROMISE_INLINE_FULFILLED {
        return;
    }
    if tag != PROMISE_SPILLED {
        settle_inline(vm, host, promise, payload, word, outcome);
        return;
    }
    let index = payload as u32;
    let mut reactions = Reactions::None;
    let mut result = Value::UNDEFINED;
    let mut is_unhandled = false;
    let mut did_settle = false;
    vm.heap.promises.mutate_bytes(index, |data| {
        let Phase::Pending(pending) = &mut data.phase else {
            return ((), None);
        };
        let before = reactions_bytes(pending);
        reactions = core::mem::take(pending);
        let (phase, value, unhandled) = match outcome {
            Ok(value) => (Phase::Fulfilled(value), value, false),
            Err(reason) => (Phase::Rejected(reason), reason, !data.handled),
        };
        data.phase = phase;
        result = value;
        is_unhandled = unhandled;
        did_settle = true;
        ((), (before != 0).then_some((before, 0)))
    });
    if !did_settle {
        return;
    }
    if result.is_gc_managed() {
        vm.heap.promises.note_write(index);
    }
    if is_unhandled {
        enqueue(vm, host, Job::report_rejection(promise));
    }
    for &reaction in reactions.as_slice() {
        enqueue(vm, host, Job::react(reaction, outcome));
    }
}

#[cold]
#[inline(never)]
fn settle_many(vm: &mut Vm, host: Host<'_>, index: u32, value: Value) {
    let mut reactions = Reactions::None;
    let mut did_settle = false;
    vm.heap.promises.mutate_bytes(index, |data| {
        let Phase::Pending(pending) = &mut data.phase else {
            return ((), None);
        };
        let before = reactions_bytes(pending);
        reactions = core::mem::take(pending);
        data.phase = Phase::Fulfilled(value);
        did_settle = true;
        ((), (before != 0).then_some((before, 0)))
    });
    if !did_settle {
        return;
    }
    if value.is_gc_managed() {
        vm.heap.promises.note_write(index);
    }
    for &reaction in reactions.as_slice() {
        enqueue(vm, host, Job::react(reaction, Ok(value)));
    }
}

crate::vm::slot::slot_dispatch!(
    pub(crate) fn settle_fulfilled -> (
        settle_fulfilled_slot,
        settle_fulfilled_slow,
        settle_fulfilled_body
    )(
        vm: &mut Vm,
        host: Host<'_>,
        promise: ObjectId,
        value: Value,
    ) -> ()
);

#[inline(always)]
fn settle_fulfilled_body(vm: &mut Vm, host: Host<'_>, promise: ObjectId, value: Value) {
    let Some(&[payload, word]) = vm.heap.cells.get(promise.raw() as usize + 1) else {
        return;
    };
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
        return;
    }
    let tag = (word >> 32) as u32;
    if tag == PROMISE_INLINE_FULFILLED {
        return;
    }
    if tag != PROMISE_SPILLED {
        settle_inline_fulfilled(vm, host, promise, payload, word, value);
        return;
    }
    let index = payload as u32;
    let mut many = false;
    let reaction = match vm.heap.promises.slot_mut(index) {
        Some(data) => match &mut data.phase {
            Phase::Pending(Reactions::None) => {
                data.phase = Phase::Fulfilled(value);
                None
            }
            Phase::Pending(Reactions::One(reaction)) => {
                let taken = *reaction;
                data.phase = Phase::Fulfilled(value);
                Some(taken)
            }
            Phase::Pending(Reactions::Many(_)) => {
                many = true;
                None
            }
            _ => return,
        },
        None => return,
    };
    if many {
        settle_many(vm, host, index, value);
        return;
    }
    if value.is_gc_managed() {
        vm.heap.promises.note_write(index);
    }
    if let Some(reaction) = reaction {
        enqueue(vm, host, Job::react(reaction, Ok(value)));
    }
}

pub(crate) fn reject_promise(vm: &mut Vm, host: Host<'_>, promise: ObjectId, reason: Value) {
    settle(vm, host, promise, Err(reason));
}

/// The caller keeps `promise` and `resolution` alive: reading `then` can run page code,
/// which can collect.
pub(crate) fn resolve_promise(vm: &mut Vm, host: Host<'_>, promise: ObjectId, resolution: Value) {
    let Some(target) = resolution.as_object() else {
        // A value that is no object can never be a thenable, so this is a plain fulfillment.
        return settle_fulfilled(vm, host, promise, resolution);
    };
    let then = if target == promise {
        Err(err(
            ErrorKind::TypeError,
            "Chaining cycle detected for promise",
        ))
    } else {
        match protocol::plain_then(vm, target) {
            Some(then) => Ok(then),
            None => protocol::get_then(vm, host, resolution),
        }
    };
    let then = match then {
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

#[cold]
#[inline(never)]
fn react_to_spill(vm: &mut Vm, promise: ObjectId, payload: u64, word: u64, reaction: Reaction) {
    let tag = (word >> 32) as u32;
    let reactions = match decode_inline_reaction(tag, payload) {
        Some(first) => Reactions::Many(vec![first, reaction]),
        None => Reactions::One(reaction),
    };
    spill_promise(
        vm,
        promise,
        word,
        PromiseData {
            phase: Phase::Pending(reactions),
            handled: true,
            reported: false,
            uses: 0,
        },
    );
}

/// `PerformPromiseThen`. The caller keeps `promise` and what `reaction` refers to alive,
/// because telling the host about a handler can run host code.
pub(super) fn react_to(vm: &mut Vm, host: Host<'_>, promise: ObjectId, reaction: Reaction) {
    let idx = promise.raw() as usize + 1;
    let Some(&[payload, word]) = vm.heap.cells.get(idx) else {
        return;
    };
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
        return;
    }
    let tag = (word >> 32) as u32;
    if tag == PROMISE_INLINE_FULFILLED {
        enqueue(
            vm,
            host,
            Job::react(reaction, Ok(Value::from_bits(payload))),
        );
        return;
    }
    if tag == PROMISE_INLINE_PENDING
        && let Some((new_tag, new_payload)) = encode_inline_reaction(reaction)
    {
        if word & u64::from(FLAG_CLEAN) != 0 {
            vm.heap.record_write(promise);
        }
        let new_word = (word & 0xFFFF_FFFF & !u64::from(FLAG_CLEAN)) | (u64::from(new_tag) << 32);
        if let Some(cell) = vm.heap.cells.get_mut(idx) {
            *cell = [new_payload, new_word];
        }
        return;
    }
    if tag != PROMISE_SPILLED {
        react_to_spill(vm, promise, payload, word, reaction);
        return;
    }
    let index = payload as u32;
    let action = {
        let Some(data) = vm.heap.promises.slot_mut(index) else {
            return;
        };
        match &mut data.phase {
            Phase::Pending(Reactions::None) => {
                data.handled = true;
                data.phase = Phase::Pending(Reactions::One(reaction));
                Ok(None)
            }
            Phase::Fulfilled(value) => {
                let v = *value;
                data.handled = true;
                Ok(Some(Ok(v)))
            }
            Phase::Rejected(reason) if !data.reported => {
                let r = *reason;
                data.handled = true;
                Ok(Some(Err(r)))
            }
            _ => Err(()),
        }
    };
    match action {
        Ok(None) => vm.heap.promises.note_write(index),
        Ok(Some(outcome)) => enqueue(vm, host, Job::react(reaction, outcome)),
        Err(()) => react_to_slow(vm, host, promise, index, reaction),
    }
}

#[cold]
#[inline(never)]
fn react_to_slow(vm: &mut Vm, host: Host<'_>, promise: ObjectId, index: u32, reaction: Reaction) {
    let outcome = vm.heap.promises.mutate_bytes(index, |data| {
        data.handled = true;
        match &mut data.phase {
            Phase::Pending(reactions) => {
                let before = reactions_bytes(reactions);
                reactions.push(reaction);
                let after = reactions_bytes(reactions);
                (None, (after != before).then_some((before, after)))
            }
            Phase::Fulfilled(value) => {
                let was_reported = core::mem::take(&mut data.reported);
                (Some((Ok(*value), was_reported)), None)
            }
            Phase::Rejected(reason) => {
                let was_reported = core::mem::take(&mut data.reported);
                (Some((Err(*reason), was_reported)), None)
            }
        }
    });
    let Some(outcome) = outcome else {
        return;
    };
    let Some((outcome, was_reported)) = outcome else {
        vm.heap.promises.note_write(index);
        return;
    };
    if was_reported {
        let _ = with_roots(vm, |vm| -> R<()> {
            vm.root_temp(Value::from_object(promise));
            reaction.visit(&mut |value| vm.root_temp(value));
            if let Err(reason) = outcome {
                vm.root_temp(reason);
            }
            host.on_promise_rejection(vm, promise, RejectionOp::Handle);
            Ok(())
        });
    }
    enqueue(vm, host, Job::react(reaction, outcome));
}

/// Checks whether a queued rejection report still needs to notify the host.
/// Avoids the cold job path when a handler attached synchronously after rejection.
#[inline(always)]
pub(super) fn is_unhandled_rejection(vm: &Vm, promise: ObjectId) -> bool {
    let Some(&[payload, word]) = vm.heap.cells.get(promise.raw() as usize + 1) else {
        return false;
    };
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8()
        || (word >> 32) as u32 != PROMISE_SPILLED
    {
        return false;
    }
    vm.heap
        .promises
        .get_raw(payload as u32)
        .is_some_and(|data| {
            matches!(data.phase, Phase::Rejected(_)) && !data.handled && !data.reported
        })
}

/// Whether the host still has to hear about this rejection; asking marks it as reported.
/// A handler can arrive between the rejection and the job that wants to report it.
pub(super) fn note_unhandled(vm: &mut Vm, promise: ObjectId) -> bool {
    data_mut(vm, promise).is_some_and(|mut data| {
        let is_rejected = matches!(data.phase, Phase::Rejected(_));
        let unhandled = is_rejected && !data.handled && !data.reported;
        data.reported |= unhandled;
        unhandled
    })
}

/// The `uses` count of a promise that is about to hand out resolving functions.
pub(super) fn resolving_uses(vm: &Vm, promise: ObjectId) -> u32 {
    let Some(&[payload, word]) = vm.heap.cells.get(promise.raw() as usize + 1) else {
        return 0;
    };
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8()
        || (word >> 32) as u32 != PROMISE_SPILLED
    {
        return 0;
    }
    vm.heap
        .promises
        .get_raw(payload as u32)
        .map_or(0, |data| data.uses)
}

/// Creates the pair that an executor or a thenable gets, and leaves both rooted.
/// The caller has opened a root frame that holds `promise`.
pub(super) fn resolving_functions(vm: &mut Vm, promise: ObjectId) -> (Value, Value) {
    let uses = resolving_uses(vm, promise);
    resolving_functions_at(vm, promise, uses)
}

/// As `resolving_functions`, for a caller that has read `uses` already.
pub(super) fn resolving_functions_at(vm: &mut Vm, promise: ObjectId, uses: u32) -> (Value, Value) {
    let [resolve, reject] = [false, true].map(|rejects| {
        let function = if uses == 0 {
            super::alloc_resolving_inline(vm, promise, rejects)
        } else {
            let slots = NativeSlots::Resolving {
                promise,
                uses,
                rejects,
            };
            functions::alloc(vm, slots, 1)
        };
        vm.root_temp(function);
        function
    });
    (resolve, reject)
}

/// Uses up the pair that was created at `uses`. False means that one of the two already
/// ran, so the call that asks has no effect.
pub(super) fn use_resolving_functions(vm: &mut Vm, promise: ObjectId, uses: u32) -> bool {
    // Spilled promises only change the counter, which the collector does not trace, so the slot
    // is read directly; inline pending promises spill through `spill_promise` and pay its barrier.
    let Some(&[payload, word]) = vm.heap.cells.get(promise.raw() as usize + 1) else {
        return false;
    };
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
        return false;
    }
    let tag = (word >> 32) as u32;
    if tag == PROMISE_INLINE_FULFILLED {
        return false;
    }
    if tag == PROMISE_SPILLED {
        let Some(data) = vm.heap.promises.slot_mut(payload as u32) else {
            return false;
        };
        if data.uses != uses {
            return false;
        }
        data.uses = uses.wrapping_add(1);
        return true;
    }
    if uses != 0 {
        return false;
    }
    let reaction = if tag == PROMISE_INLINE_PENDING {
        None
    } else {
        match decode_inline_reaction(tag, payload) {
            Some(reaction) => Some(reaction),
            None => return false,
        }
    };
    let (phase, handled) = match reaction {
        None => (Phase::Pending(Reactions::None), false),
        Some(reaction) => (Phase::Pending(Reactions::One(reaction)), true),
    };
    spill_promise(
        vm,
        promise,
        word,
        PromiseData {
            phase,
            handled,
            reported: false,
            uses: 1,
        },
    );
    true
}

/// Whether a promise handed out resolving functions at `uses == 0` has already settled.
pub(super) fn is_already_resolved_at_zero(vm: &Vm, promise: ObjectId) -> bool {
    let Some(&[payload, word]) = vm.heap.cells.get(promise.raw() as usize + 1) else {
        return false;
    };
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
        return false;
    }
    let tag = (word >> 32) as u32;
    if tag == PROMISE_INLINE_FULFILLED {
        return true;
    }
    if tag == PROMISE_SPILLED {
        return vm
            .heap
            .promises
            .get_raw(payload as u32)
            .is_none_or(|data| data.uses != 0);
    }
    false
}

/// Fulfills an inline pending promise directly when `value` cannot be a thenable.
/// Returns `false` for anything that needs the general resolve path.
pub(super) fn try_resolve_inline_fast(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    value: Value,
) -> bool {
    if let Some(target) = value.as_object()
        && (target == promise
            || !crate::vm::lookup_data(vm, target, vm.atom_then)
                .is_some_and(|then| !then.is_object()))
    {
        return false;
    }
    let Some(&[p_payload, p_word]) = vm.heap.cells.get(promise.raw() as usize + 1) else {
        return false;
    };
    if ((p_word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
        return false;
    }
    let tag = (p_word >> 32) as u32;
    if tag == PROMISE_INLINE_FULFILLED {
        return true;
    }
    if tag != PROMISE_SPILLED {
        settle_inline_fulfilled(vm, host, promise, p_payload, p_word, value);
        return true;
    }
    if use_resolving_functions(vm, promise, 0) {
        settle_fulfilled(vm, host, promise, value);
    }
    true
}

/// Rejects `promise` when an in-loop `new Promise(executor)` throws synchronously.
/// Returns `true` when the caller has to report the rejection.
pub(crate) fn reject_from_executor(vm: &mut Vm, promise: ObjectId, reason: Value) -> bool {
    let Some(&[payload, word]) = vm.heap.cells.get(promise.raw() as usize + 1) else {
        return false;
    };
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
        return false;
    }
    let tag = (word >> 32) as u32;
    if tag == PROMISE_INLINE_FULFILLED {
        return false;
    }
    if tag != PROMISE_SPILLED {
        spill_promise(
            vm,
            promise,
            word,
            PromiseData {
                phase: Phase::Rejected(reason),
                handled: false,
                reported: false,
                uses: 1,
            },
        );
        return true;
    }
    let index = payload as u32;
    let unhandled = {
        let Some(data) = vm.heap.promises.slot_mut(index) else {
            return false;
        };
        if data.uses != 0 || !matches!(data.phase, Phase::Pending(_)) {
            return false;
        }
        data.uses = 1;
        data.phase = Phase::Rejected(reason);
        !data.handled
    };
    if reason.is_gc_managed() {
        vm.heap.promises.note_write(index);
    }
    unhandled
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
    let uses = resolving_uses(vm, promise);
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
    // `new Promise` hands the intrinsic constructor to us as the new target, which says
    // both that this is a construct call and where the prototype comes from.
    let intrinsic = matches!(
        (this.as_object(), vm.intrinsics.promise.ctor),
        (Some(id), Some(ctor)) if id == ctor
    );
    if !intrinsic && !is_construct_call(vm, this, promise_ctor) {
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
        let proto = if intrinsic {
            protocol::intrinsic_prototype(vm)
        } else {
            new_target_prototype(vm, host, this, vm.intrinsics.promise.proto)?
        };
        if let Some(proto) = proto {
            vm.root_temp(Value::from_object(proto));
        }
        let promise = new_promise_with_proto(vm, proto);
        let value = Value::from_object(promise);
        vm.root_temp(value);
        call_with_resolving_functions(vm, host, promise, executor, Value::UNDEFINED);
        Ok(value)
    })
}
