// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The microtask queue. Promise jobs are records rather than closures, but they wait in the
//! same queue as `queueMicrotask` callbacks, because their order is visible to the page.

use alloc::collections::VecDeque;

use crate::builtins::object::is_callable;
use crate::builtins::{Host, R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::heap::promise::{
    PROMISE_INLINE_ADOPT, PROMISE_INLINE_FULFILLED, PROMISE_INLINE_PENDING, PROMISE_SPILLED,
};
use crate::heap::{FLAG_CLEAN, ObjectKind, Reaction, ReactionTarget};
use crate::host::RejectionOp;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NATIVE_WORK_PER_STEP, Vm};

use super::{combinators, protocol, reactions, state};

/// One queued microtask. An embedder that runs its own queue stores jobs without looking
/// inside, and gives each one back to `run_job` in the order it accepted them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Job(Kind);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Callback(Value),
    React {
        reaction: Reaction,
        rejected: bool,
        result: Value,
    },
    CallThen {
        promise: ObjectId,
        thenable: ObjectId,
        then: ObjectId,
    },
    ReportRejection(ObjectId),
}

// A page that starts many promises at once has a job for each of them in the queue, which grows
// by doubling. So one more word per job can cost it a megabyte.
const _: () = assert!(size_of::<Job>() == 32);

const EMPTY_JOB: Job = Job(Kind::Callback(Value::UNDEFINED));

// Boxed slice plus u32 indices keeps `JobQueue` within `VecDeque<Job>` size on both targets.
// Empty queues hold a dangling slice with zero heap allocation until the first job arrives.
#[derive(Clone, Debug, Default)]
pub(crate) struct JobQueue {
    buf: alloc::boxed::Box<[Job]>,
    head: u32,
    len: u32,
}

const _: () = assert!(size_of::<JobQueue>() <= size_of::<VecDeque<Job>>());

impl JobQueue {
    pub(crate) fn new() -> Self {
        Self {
            buf: alloc::boxed::Box::default(),
            head: 0,
            len: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.len as usize
    }

    #[inline(always)]
    pub(crate) fn capacity(&self) -> usize {
        self.buf.len()
    }

    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        if self.len == 0 {
            self.buf = alloc::boxed::Box::default();
            self.head = 0;
        }
    }

    #[inline(always)]
    pub(crate) fn push_back(&mut self, job: Job) {
        let cap = self.buf.len();
        let len = self.len as usize;
        if len < cap {
            let slot = (self.head.wrapping_add(self.len) as usize) & (cap - 1);
            self.buf[slot] = job;
            self.len += 1;
            return;
        }
        self.push_back_grow(job);
    }

    #[cold]
    #[inline(never)]
    fn push_back_grow(&mut self, job: Job) {
        let new_cap = (self.buf.len() * 2).max(16);
        assert!(
            new_cap <= (1usize << 30),
            "microtask queue capacity overflow"
        );
        let mut new_buf = alloc::vec![EMPTY_JOB; new_cap].into_boxed_slice();
        let len = self.len as usize;
        if len != 0 {
            let mask = self.buf.len() - 1;
            for (i, slot) in new_buf.iter_mut().take(len).enumerate() {
                *slot = self.buf[(self.head.wrapping_add(i as u32) as usize) & mask];
            }
        }
        new_buf[len] = job;
        self.buf = new_buf;
        self.head = 0;
        self.len += 1;
    }

    #[inline(always)]
    pub(crate) fn front(&self) -> Option<&Job> {
        if self.len == 0 {
            return None;
        }
        self.buf.get((self.head as usize) & (self.buf.len() - 1))
    }

    #[cfg(any(test, target_arch = "x86_64"))]
    #[inline(always)]
    pub(crate) fn peek_ahead(&self, offset: usize) -> Option<&Job> {
        if offset >= self.len as usize {
            return None;
        }
        self.buf
            .get((self.head.wrapping_add(offset as u32) as usize) & (self.buf.len() - 1))
    }

    #[inline(always)]
    pub(crate) fn pop_front(&mut self) -> Option<Job> {
        if self.len == 0 {
            return None;
        }
        let mask = self.buf.len() - 1;
        let job = self.buf[(self.head as usize) & mask];
        self.head = self.head.wrapping_add(1);
        self.len -= 1;
        Some(job)
    }

    #[inline(always)]
    pub(crate) fn discard_front(&mut self) {
        if self.len != 0 {
            self.head = self.head.wrapping_add(1);
            self.len -= 1;
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Job> {
        (0..self.len as usize).map(move |i| {
            &self.buf[(self.head.wrapping_add(i as u32) as usize) & (self.buf.len() - 1)]
        })
    }
}

impl Job {
    pub(super) fn react(reaction: Reaction, outcome: Result<Value, Value>) -> Self {
        let (Ok(result) | Err(result)) = outcome;
        Self(Kind::React {
            reaction,
            rejected: outcome.is_err(),
            result,
        })
    }

    pub(super) fn call_then(promise: ObjectId, thenable: ObjectId, then: ObjectId) -> Self {
        Self(Kind::CallThen {
            promise,
            thenable,
            then,
        })
    }

    pub(super) fn report_rejection(promise: ObjectId) -> Self {
        Self(Kind::ReportRejection(promise))
    }

    #[inline]
    pub(crate) fn visit(self, visit: &mut (impl FnMut(Value) + ?Sized)) {
        match self.0 {
            Kind::Callback(callback) => visit(callback),
            Kind::React {
                reaction, result, ..
            } => {
                reaction.visit(visit);
                visit(result);
            }
            Kind::CallThen {
                promise,
                thenable,
                then,
            } => {
                for id in [promise, thenable, then] {
                    visit(Value::from_object(id));
                }
            }
            Kind::ReportRejection(promise) => visit(Value::from_object(promise)),
        }
    }
}

#[inline(always)]
pub(super) fn enqueue(vm: &mut Vm, host: Host<'_>, job: Job) {
    if !vm.skip_host_microtask && enqueue_host(vm, host, job) {
        return;
    }
    enqueue_local(vm, job);
}

#[inline(always)]
fn enqueue_local(vm: &mut Vm, job: Job) {
    if vm.microtasks.len() < vm.microtasks.capacity() {
        vm.microtasks.push_back(job);
    } else {
        enqueue_local_grow(vm, job);
    }
}

#[cold]
#[inline(never)]
fn enqueue_local_grow(vm: &mut Vm, job: Job) {
    reserve_microtask_room(vm);
    vm.microtasks.push_back(job);
}

#[cold]
#[inline(never)]
fn enqueue_host(vm: &mut Vm, host: Host<'_>, job: Job) -> bool {
    host.queue_microtask(vm, job).is_some()
}

#[cold]
#[inline(never)]
fn reserve_microtask_room(vm: &mut Vm) {
    let cap = vm.microtasks.capacity();
    let new_bytes = cap
        .saturating_add(1)
        .next_power_of_two()
        .saturating_mul(size_of::<Job>());
    if new_bytes >= 128 * 1024 {
        vm.heap.ensure_room_below(new_bytes);
    }
}

/// Takes the oldest job. A burst of jobs should not hold on to its memory once the queue is
/// empty again.
fn next_job(queue: &mut VecDeque<Job>) -> Option<Job> {
    let job = queue.pop_front();
    if queue.is_empty() && queue.capacity() > 1024 {
        queue.shrink_to_fit();
    }
    job
}

#[cold]
#[inline(never)]
fn run_callback(vm: &mut Vm, host: Host<'_>, callback: Value) -> R<()> {
    if !is_callable(vm, callback) {
        return Err(err(ErrorKind::TypeError, "microtask is not callable"));
    }
    vm.call_value(callback, Value::UNDEFINED, &[], host)?;
    Ok(())
}

#[cold]
#[inline(never)]
fn report_rejection_job(vm: &mut Vm, host: Host<'_>, promise: ObjectId) -> R<()> {
    if state::note_unhandled(vm, promise) {
        host.on_promise_rejection(vm, promise, RejectionOp::Reject);
    }
    Ok(())
}

struct ActiveJobGuard<'a> {
    vm: &'a mut Vm,
    prev: Option<Job>,
    prev_skip: bool,
    prev_await_depth: u32,
    prev_await_steps: usize,
}

impl Drop for ActiveJobGuard<'_> {
    fn drop(&mut self) {
        self.vm.active_job = self.prev;
        self.vm.skip_host_microtask = self.prev_skip;
        self.vm
            .set_await_fast(self.prev_await_depth, self.prev_await_steps);
    }
}

fn run_job_inner(vm: &mut Vm, host: Host<'_>, job: Job, guarded: bool) -> R<()> {
    vm.check_runnable()?;
    vm.safe_point(host);
    vm.take_pending_error().map_or(Ok(()), Err)?;
    let outcome = match job.0 {
        Kind::Callback(callback) => run_callback(vm, host, callback),
        Kind::React {
            reaction,
            rejected,
            result,
        } => {
            vm.charge_work(NATIVE_WORK_PER_STEP)?;
            let outcome = if rejected { Err(result) } else { Ok(result) };
            reactions::run(vm, host, reaction, outcome, guarded)
        }
        Kind::CallThen {
            promise,
            thenable,
            then,
        } => {
            vm.charge_work(NATIVE_WORK_PER_STEP)?;
            reactions::call_then(vm, host, promise, thenable, then);
            Ok(())
        }
        Kind::ReportRejection(promise) => report_rejection_job(vm, host, promise),
    };
    outcome?;
    vm.take_pending_error().map_or(Ok(()), Err)?;
    Ok(())
}

/// Runs one job to its end. Promise jobs pay one step of fuel each, or a chain that keeps
/// extending itself would outlive the budget of the script that started it.
pub fn run_job(vm: &mut Vm, host: Host<'_>, job: Job) -> R<()> {
    let prev = vm.active_job;
    let prev_skip = vm.skip_host_microtask;
    let (prev_await_depth, prev_await_steps) = vm.await_fast();
    let guard = ActiveJobGuard {
        vm,
        prev,
        prev_skip,
        prev_await_depth,
        prev_await_steps,
    };
    guard.vm.active_job = Some(job);
    with_roots(guard.vm, |vm| run_job_inner(vm, host, job, false))
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn drain_slow(vm: &mut Vm, host: Host<'_>, max_steps: usize, guarded: bool) -> R<usize> {
    let root_base = vm.heap.roots.len();
    let mut count = 0usize;
    while count < max_steps {
        let Some(job) = vm.microtasks.pop_front() else {
            break;
        };
        vm.active_job = Some(job);
        let outcome = run_job_inner(vm, host, job, guarded);
        if vm.heap.roots.len() != root_base {
            vm.heap.roots.truncate(root_base);
        }
        outcome?;
        count += 1;
    }
    if vm.microtasks.is_empty() && vm.microtasks.capacity() > 1024 {
        vm.microtasks.shrink_to_fit();
    }
    if vm.microtasks.is_empty() && vm.has_pooled_async_records() {
        crate::vm::clear_async_record_pool(vm);
    }
    Ok(count)
}

#[inline(always)]
fn call_then_job(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    thenable: ObjectId,
    then: ObjectId,
    root_base: usize,
) -> R<()> {
    vm.charge_one_step()?;
    let index = thenable.raw() as usize;
    let Some([first, second]) = vm.heap.cells.get(index..index + 2) else {
        call_then_cold(vm, host, promise, thenable, then, root_base);
        return Ok(());
    };
    let (header, payload, word) = (first[0], second[0], second[1]);
    let Some(proto) = vm.intrinsics.promise.proto else {
        call_then_cold(vm, host, promise, thenable, then, root_base);
        return Ok(());
    };
    let matches = header == u64::from(ShapeId::EMPTY.0) | (u64::from(proto.raw()) << 32)
        && ((word >> 16) & 0xFF) as u8 == ObjectKind::Promise.as_u8()
        && protocol::protocol_is_intact(vm)
        && vm.intrinsics.promise.then == Some(then);
    if !matches {
        call_then_cold(vm, host, promise, thenable, then, root_base);
        return Ok(());
    }
    if (word >> 32) as u32 == PROMISE_INLINE_FULFILLED {
        let value = Value::from_bits(payload);
        enqueue(vm, host, Job::react(Reaction::Adopt(promise), Ok(value)));
    } else {
        state::react_to(vm, host, thenable, Reaction::Adopt(promise));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn call_then_cold(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    thenable: ObjectId,
    then: ObjectId,
    root_base: usize,
) {
    vm.active_job = Some(Job::call_then(promise, thenable, then));
    reactions::call_then_slow(vm, host, promise, thenable, then);
    vm.active_job = None;
    vm.heap.roots.truncate(root_base);
}

#[inline(always)]
fn settle_fulfilled_drain(vm: &mut Vm, host: Host<'_>, promise: ObjectId, value: Value) {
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
        let reaction = state::decode_fulfilled_inline_reaction(tag, payload);
        let mut new_word = (word & 0xFFFF_FFFF) | (u64::from(PROMISE_INLINE_FULFILLED) << 32);
        if value.is_gc_managed() && word & u64::from(FLAG_CLEAN) != 0 {
            vm.heap.record_write(promise);
            new_word &= !u64::from(FLAG_CLEAN);
        }
        if let Some(cell) = vm.heap.cells.get_mut(idx) {
            *cell = [value.to_bits(), new_word];
        }
        if let Some(reaction) = reaction {
            enqueue(vm, host, Job::react(reaction, Ok(value)));
        }
        return;
    }
    state::settle_fulfilled(vm, host, promise, value);
}

#[inline(always)]
fn settle_derived_fast(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    rejected: bool,
    result: Value,
    root_base: usize,
) {
    if rejected {
        state::reject_promise(vm, host, promise, result);
        return;
    }
    if !result.is_object() {
        settle_fulfilled_drain(vm, host, promise, result);
        return;
    }
    if let Some(id) = result.as_object()
        && id != promise
        && crate::vm::lookup_data(vm, id, vm.atom_then).is_some_and(|t| !t.is_object())
    {
        settle_fulfilled_drain(vm, host, promise, result);
        return;
    }
    resolve_derived_cold(vm, host, promise, result, root_base);
}

#[cold]
#[inline(never)]
fn resolve_derived_cold(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    result: Value,
    root_base: usize,
) {
    vm.root_temp(Value::from_object(promise));
    vm.root_temp(result);
    state::resolve_promise(vm, host, promise, result);
    vm.heap.roots.truncate(root_base);
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn run_react(
    vm: &mut Vm,
    host: Host<'_>,
    reaction: Reaction,
    rejected: bool,
    result: Value,
    root_base: usize,
    cache: &mut crate::vm::ReactionChunkCache,
    count: &mut usize,
    max_steps: usize,
) -> R<()> {
    match reaction {
        Reaction::Adopt(promise) => {
            vm.charge_one_step()?;
            settle_derived_fast(vm, host, promise, rejected, result, root_base);
        }
        Reaction::Handlers {
            on_fulfilled,
            on_rejected,
            target,
        } => {
            vm.charge_one_step()?;
            run_handlers_fast(
                vm,
                host,
                on_fulfilled,
                on_rejected,
                target,
                rejected,
                result,
                root_base,
                cache,
            )?;
        }
        Reaction::Await { frame, promise } => {
            vm.charge_one_step()?;
            let budget = if vm.skip_host_microtask {
                max_steps.saturating_sub(*count + 1)
            } else {
                0
            };
            *count += run_await_job(
                vm, host, frame, promise, rejected, result, root_base, budget,
            );
        }
        Reaction::AsyncGenerator { generator, stage } => {
            vm.charge_one_step()?;
            run_async_generator_job(vm, host, generator, stage, rejected, result, root_base);
        }
        Reaction::Element { combinator, index } => {
            vm.charge_one_step()?;
            run_element_job(vm, host, combinator, index, rejected, result, root_base);
        }
        Reaction::Finally {
            on_finally,
            derived,
        } => {
            vm.charge_one_step()?;
            run_finally_fast(
                vm, host, on_finally, derived, rejected, result, root_base, cache,
            )?;
        }
        Reaction::DelayAdopt(derived) => {
            vm.charge_one_step()?;
            if protocol::protocol_is_intact(vm) {
                enqueue(
                    vm,
                    host,
                    Job::react(
                        Reaction::Adopt(derived),
                        if rejected { Err(result) } else { Ok(result) },
                    ),
                );
            } else {
                reactions::delay_adopt_slow(vm, host, derived, rejected, result);
                vm.heap.roots.truncate(root_base);
            }
        }
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn drain_failure_cold(vm: &mut Vm) -> crate::error::JsError {
    if let Some(error) = vm.take_pending_error() {
        return error;
    }
    vm.terminated_error()
        .unwrap_or_else(|| err(ErrorKind::InternalError, "missing drain failure"))
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn run_handlers_fast(
    vm: &mut Vm,
    host: Host<'_>,
    on_fulfilled: Option<ObjectId>,
    on_rejected: Option<ObjectId>,
    target: ReactionTarget,
    rejected: bool,
    result: Value,
    root_base: usize,
    cache: &mut crate::vm::ReactionChunkCache,
) -> R<()> {
    #[cfg(target_arch = "x86_64")]
    if let Some(Job(Kind::React {
        reaction: Reaction::Handlers {
            on_fulfilled: Some(h),
            ..
        },
        ..
    })) = vm.microtasks.peek_ahead(4)
        && let Some(cell) = vm.heap.cells.get(h.raw() as usize + 1)
    {
        crate::platform::prefetch_read(cell);
    }
    let (handler, value) = if rejected {
        (on_rejected, result)
    } else {
        (on_fulfilled, result)
    };
    let ReactionTarget::Promise(derived) = target else {
        return run_handlers_other(
            vm,
            host,
            on_fulfilled,
            on_rejected,
            target,
            rejected,
            result,
            root_base,
        );
    };
    let Some(handler) = handler else {
        settle_derived_fast(vm, host, derived, rejected, value, root_base);
        return Ok(());
    };
    vm.root_temp(Value::from_object(derived));
    let outcome = crate::vm::call_reaction_handler_cached_slot(vm, host, handler, value, cache);
    if vm.is_terminated() {
        vm.heap.roots.truncate(root_base);
        return Err(drain_failure_cold(vm));
    }
    settle_handler_outcome(vm, host, derived, outcome);
    vm.heap.roots.truncate(root_base);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn run_finally_fast(
    vm: &mut Vm,
    host: Host<'_>,
    on_finally: ObjectId,
    derived: ObjectId,
    rejected: bool,
    result: Value,
    root_base: usize,
    cache: &mut crate::vm::ReactionChunkCache,
) -> R<()> {
    vm.root_temp(Value::from_object(derived));
    if result.is_gc_managed() {
        vm.root_temp(result);
    }
    let outcome = crate::vm::call_reaction_handler_zero_slot(vm, host, on_finally, cache);
    if vm.is_terminated() {
        vm.heap.roots.truncate(root_base);
        return Err(drain_failure_cold(vm));
    }
    match outcome {
        Err(reason) => {
            if reason.is_gc_managed() {
                vm.root_temp(reason);
            }
            state::reject_promise(vm, host, derived, reason);
        }
        Ok(res) => {
            if !res.is_object() && protocol::protocol_is_intact(vm) {
                enqueue(
                    vm,
                    host,
                    Job::react(
                        Reaction::DelayAdopt(derived),
                        if rejected { Err(result) } else { Ok(result) },
                    ),
                );
            } else {
                reactions::finish_finally_slow(vm, host, derived, res, rejected, result);
            }
        }
    }
    vm.heap.roots.truncate(root_base);
    Ok(())
}

#[inline(always)]
fn settle_handler_outcome(
    vm: &mut Vm,
    host: Host<'_>,
    derived: ObjectId,
    outcome: Result<Value, Value>,
) {
    match outcome {
        Ok(res) if !res.is_object() => settle_fulfilled_drain(vm, host, derived, res),
        Ok(res) => settle_object_outcome(vm, host, derived, res),
        Err(reason) => state::reject_promise(vm, host, derived, reason),
    }
}

#[inline(always)]
fn settle_object_outcome(vm: &mut Vm, host: Host<'_>, derived: ObjectId, res: Value) {
    let id = res.as_object();
    if let Some(id) = id
        && id != derived
        && protocol::is_plain(vm, id)
        && let Some(then_id) = vm.intrinsics.promise.then
    {
        enqueue(vm, host, Job::call_then(derived, id, then_id));
        return;
    }
    if let Some(id) = id
        && id != derived
        && crate::vm::lookup_data(vm, id, vm.atom_then).is_some_and(|t| !t.is_object())
    {
        settle_fulfilled_drain(vm, host, derived, res);
        return;
    }
    vm.root_temp(res);
    state::resolve_promise(vm, host, derived, res);
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_handlers_other(
    vm: &mut Vm,
    host: Host<'_>,
    on_fulfilled: Option<ObjectId>,
    on_rejected: Option<ObjectId>,
    target: ReactionTarget,
    rejected: bool,
    result: Value,
    root_base: usize,
) -> R<()> {
    let reaction = Reaction::Handlers {
        on_fulfilled,
        on_rejected,
        target,
    };
    let outcome = if rejected { Err(result) } else { Ok(result) };
    vm.active_job = Some(Job::react(reaction, outcome));
    let outcome = reactions::run(vm, host, reaction, outcome, true);
    vm.active_job = None;
    vm.heap.roots.truncate(root_base);
    outcome
}

#[allow(clippy::too_many_arguments)]
fn run_await_job(
    vm: &mut Vm,
    host: Host<'_>,
    frame: ObjectId,
    promise: ObjectId,
    rejected: bool,
    result: Value,
    root_base: usize,
    budget: usize,
) -> usize {
    vm.root_temp(Value::from_object(frame));
    vm.root_temp(Value::from_object(promise));
    if result.is_gc_managed() {
        vm.root_temp(result);
    }
    let extra =
        crate::vm::resume_async_fn(vm, host, frame, promise, rejected, result, true, budget);
    vm.heap.roots.truncate(root_base);
    extra
}

fn run_async_generator_job(
    vm: &mut Vm,
    host: Host<'_>,
    generator: ObjectId,
    stage: crate::heap::AsyncStage,
    rejected: bool,
    result: Value,
    root_base: usize,
) {
    vm.root_temp(Value::from_object(generator));
    if result.is_gc_managed() {
        vm.root_temp(result);
    }
    let outcome = if rejected { Err(result) } else { Ok(result) };
    crate::vm::resume_async_generator(vm, host, generator, stage, outcome, true);
    vm.heap.roots.truncate(root_base);
}

fn run_element_job(
    vm: &mut Vm,
    host: Host<'_>,
    combinator: ObjectId,
    index: u32,
    rejected: bool,
    result: Value,
    root_base: usize,
) {
    vm.root_temp(Value::from_object(combinator));
    if result.is_gc_managed() {
        vm.root_temp(result);
    }
    let outcome = if rejected { Err(result) } else { Ok(result) };
    combinators::finish_element(vm, host, combinator, index, outcome);
    vm.heap.roots.truncate(root_base);
}

#[cold]
#[inline(never)]
fn run_cold_job(vm: &mut Vm, host: Host<'_>, job: Job, root_base: usize) -> R<()> {
    vm.active_job = Some(job);
    let outcome = match job.0 {
        Kind::Callback(callback) => run_callback(vm, host, callback),
        Kind::ReportRejection(promise) => report_rejection_job(vm, host, promise),
        _ => Ok(()),
    };
    vm.active_job = None;
    vm.heap.roots.truncate(root_base);
    outcome
}

#[inline(never)]
fn drain_call_then_wave(vm: &mut Vm, count: &mut usize, max_steps: usize) -> R<()> {
    if !vm.skip_host_microtask || !protocol::protocol_is_intact(vm) {
        return Ok(());
    }
    let Some(proto) = vm.intrinsics.promise.proto else {
        return Ok(());
    };
    let Some(then_id) = vm.intrinsics.promise.then else {
        return Ok(());
    };
    let expected_header = u64::from(ShapeId::EMPTY.0) | (u64::from(proto.raw()) << 32);
    while *count < max_steps {
        let Some(front) = vm.microtasks.front() else {
            break;
        };
        let (promise, thenable) = match front.0 {
            Kind::CallThen {
                promise,
                thenable,
                then,
            } if then == then_id => (promise, thenable),
            _ => break,
        };
        #[cfg(target_arch = "x86_64")]
        if let Some(Job(Kind::CallThen {
            thenable: ahead_id, ..
        })) = vm.microtasks.peek_ahead(8)
            && let Some(cell) = vm.heap.cells.get(ahead_id.raw() as usize)
        {
            crate::platform::prefetch_read(cell);
        }
        let index = thenable.raw() as usize;
        let (payload, word) = {
            let Some([first, second]) = vm.heap.cells.get(index..index + 2) else {
                break;
            };
            if first[0] != expected_header
                || ((second[1] >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8()
            {
                break;
            }
            let tag = (second[1] >> 32) as u32;
            if tag != PROMISE_INLINE_FULFILLED && tag != PROMISE_INLINE_PENDING {
                break;
            }
            (second[0], second[1])
        };
        let tag = (word >> 32) as u32;
        vm.charge_one_step()?;
        vm.microtasks.discard_front();
        if tag == PROMISE_INLINE_FULFILLED {
            enqueue_local(
                vm,
                Job::react(Reaction::Adopt(promise), Ok(Value::from_bits(payload))),
            );
        } else {
            if word & u64::from(FLAG_CLEAN) != 0 {
                vm.heap.record_write(thenable);
            }
            let new_word = (word & 0xFFFF_FFFF & !u64::from(FLAG_CLEAN))
                | (u64::from(PROMISE_INLINE_ADOPT) << 32);
            if let Some(cell) = vm.heap.cells.get_mut(index + 1) {
                *cell = [u64::from(promise.raw()), new_word];
            }
        }
        *count += 1;
    }
    Ok(())
}

#[inline(never)]
fn drain_adopt_wave(vm: &mut Vm, count: &mut usize, max_steps: usize) -> R<()> {
    if !vm.skip_host_microtask {
        return Ok(());
    }
    while *count < max_steps {
        let Some(front) = vm.microtasks.front() else {
            break;
        };
        let (promise, result) = match front.0 {
            Kind::React {
                reaction: Reaction::Adopt(promise),
                rejected: false,
                result,
            } if !result.is_object() => (promise, result),
            _ => break,
        };
        #[cfg(target_arch = "x86_64")]
        if let Some(Job(Kind::React {
            reaction: Reaction::Adopt(ahead_p),
            ..
        })) = vm.microtasks.peek_ahead(8)
            && let Some(cell) = vm.heap.cells.get(ahead_p.raw() as usize + 1)
        {
            crate::platform::prefetch_read(cell);
        }
        let idx = promise.raw() as usize + 1;
        let (payload, word) = {
            let Some(&[payload, word]) = vm.heap.cells.get(idx) else {
                break;
            };
            if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
                break;
            }
            let tag = (word >> 32) as u32;
            if tag == PROMISE_SPILLED {
                break;
            }
            (payload, word)
        };
        let tag = (word >> 32) as u32;
        vm.charge_one_step()?;
        vm.microtasks.discard_front();
        if tag != PROMISE_INLINE_FULFILLED {
            let reaction = state::decode_fulfilled_inline_reaction(tag, payload);
            let mut new_word = (word & 0xFFFF_FFFF) | (u64::from(PROMISE_INLINE_FULFILLED) << 32);
            if result.is_gc_managed() && word & u64::from(FLAG_CLEAN) != 0 {
                vm.heap.record_write(promise);
                new_word &= !u64::from(FLAG_CLEAN);
            }
            if let Some(cell) = vm.heap.cells.get_mut(idx) {
                *cell = [result.to_bits(), new_word];
            }
            if let Some(reaction) = reaction {
                enqueue_local(vm, Job::react(reaction, Ok(result)));
            }
        }
        *count += 1;
    }
    Ok(())
}

#[inline(never)]
fn drain_slot(vm: &mut Vm, host: Host<'_>, max_steps: usize) -> R<usize> {
    let root_base = vm.heap.roots.len();
    let mut cache = crate::vm::ReactionChunkCache::EMPTY;
    let mut count = 0usize;
    if max_steps > 0 {
        if vm.pending_error.is_some() {
            return Err(drain_failure_cold(vm));
        }
        if !vm.microtasks.is_empty() {
            vm.check_runnable()?;
        }
    }
    while count < max_steps {
        if vm.microtasks.is_empty() {
            break;
        }
        vm.safe_point(host);
        let Some(&front) = vm.microtasks.front() else {
            break;
        };
        match front.0 {
            Kind::CallThen {
                promise,
                thenable,
                then,
            } => {
                if vm.skip_host_microtask {
                    let before = count;
                    drain_call_then_wave(vm, &mut count, max_steps)?;
                    if count != before {
                        continue;
                    }
                }
                vm.microtasks.discard_front();
                call_then_job(vm, host, promise, thenable, then, root_base)?;
            }
            Kind::React {
                reaction: Reaction::Adopt(promise),
                rejected: false,
                result,
            } if !result.is_object() && vm.skip_host_microtask => {
                let before = count;
                drain_adopt_wave(vm, &mut count, max_steps)?;
                if count != before {
                    continue;
                }
                vm.microtasks.discard_front();
                run_react(
                    vm,
                    host,
                    Reaction::Adopt(promise),
                    false,
                    result,
                    root_base,
                    &mut cache,
                    &mut count,
                    max_steps,
                )?;
            }
            Kind::React {
                reaction,
                rejected,
                result,
            } => {
                vm.microtasks.discard_front();
                run_react(
                    vm, host, reaction, rejected, result, root_base, &mut cache, &mut count,
                    max_steps,
                )?;
            }
            Kind::Callback(_) => {
                vm.microtasks.discard_front();
                run_cold_job(vm, host, front, root_base)?;
            }
            Kind::ReportRejection(promise) => {
                vm.microtasks.discard_front();
                if state::is_unhandled_rejection(vm, promise) {
                    run_cold_job(vm, host, front, root_base)?;
                }
            }
        }
        if vm.is_terminated() || vm.pending_error.is_some() {
            return Err(drain_failure_cold(vm));
        }
        count += 1;
    }
    if vm.microtasks.is_empty() && vm.microtasks.capacity() > 1024 {
        vm.microtasks.shrink_to_fit();
    }
    if vm.microtasks.is_empty() && vm.has_pooled_async_records() {
        crate::vm::clear_async_record_pool(vm);
    }
    Ok(count)
}

/// Drains queued promise and `queueMicrotask` jobs in FIFO order. An error ends the drain
/// and leaves the rest queued, so that the embedder can report it before it goes on.
pub fn drain_microtasks(vm: &mut Vm, host: Host<'_>, max_steps: usize) -> R<usize> {
    if vm.is_poisoned() {
        vm.check_runnable()?;
    }
    if max_steps == 0 || vm.microtasks.is_empty() {
        return Ok(0);
    }
    crate::vm::with_microtask_drain(vm, host, |vm, host, guarded| {
        let prev = vm.active_job;
        let prev_skip = vm.skip_host_microtask;
        let (prev_await_depth, prev_await_steps) = vm.await_fast();
        vm.skip_host_microtask = !host.queues_microtasks();
        let guard = ActiveJobGuard {
            vm,
            prev,
            prev_skip,
            prev_await_depth,
            prev_await_steps,
        };
        if guarded && core::ptr::eq(guard.vm, crate::vm::slot::addr()) {
            drain_slot(guard.vm, host, max_steps)
        } else {
            drain_slow(guard.vm, host, max_steps, guarded)
        }
    })
}

pub(super) fn queue_microtask(vm: &mut Vm, host: Host<'_>, _: Value, args: &[Value]) -> R<Value> {
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(err(
            ErrorKind::TypeError,
            "queueMicrotask callback is not callable",
        ));
    }
    enqueue(vm, host, Job(Kind::Callback(callback)));
    Ok(Value::UNDEFINED)
}

impl Vm {
    /// Queues a microtask that the embedder's own queue accepted. It stays a root until the
    /// embedder takes it back to run it.
    pub fn push_host_microtask(&mut self, job: Job) {
        self.host_microtasks
            .get_or_insert_with(|| alloc::boxed::Box::new(VecDeque::new()))
            .push_back(job);
    }

    /// Pops the oldest accepted microtask for the embedder callback to run. Whatever the job
    /// refers to is no longer a root until `run_job` gets it.
    pub fn pop_host_microtask(&mut self) -> Option<Job> {
        next_job(self.host_microtasks.as_deref_mut()?)
    }

    /// Drops the newest accepted job when the embedder could not schedule it. Any other job
    /// at the end of the queue belongs to code that ran in between.
    pub fn drop_last_host_microtask(&mut self, job: Job) {
        if let Some(queue) = self.host_microtasks.as_deref_mut()
            && queue.back() == Some(&job)
        {
            queue.pop_back();
        }
    }
}

/// A separate FIFO queue of callbacks, for standalone scheduling and tests.
/// Promise jobs never enter it, because their order depends on the queue of the VM.
#[derive(Default, Debug)]
pub struct MicrotaskQueue {
    jobs: VecDeque<Value>,
}

impl MicrotaskQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&mut self, job: Value) {
        self.jobs.push_back(job);
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    /// Drains up to `max_steps` queued jobs in FIFO order. All of them stay rooted until the
    /// end, since the collector does not know this queue.
    pub fn drain_microtasks(&mut self, vm: &mut Vm, host: Host<'_>, max_steps: usize) -> R<usize> {
        with_roots(vm, |vm| {
            for &job in self.jobs.iter() {
                vm.root_temp(job);
            }
            let mut count = 0usize;
            while count < max_steps {
                let Some(job) = self.jobs.pop_front() else {
                    break;
                };
                run_callback(vm, host, job)?;
                count += 1;
            }
            Ok(count)
        })
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::drain_microtasks;
    use crate::realm::Realm;
    use crate::DefaultHost;

    #[test]
    fn a_large_promise_queue_drains() {
        let jobs = if cfg!(feature = "gc_zeal") {
            300
        } else {
            300_000
        };
        let mut realm = Realm::new().expect("realm");
        let host = &mut DefaultHost;
        realm
            .vm
            .eval_source(
                &format!("for (let i = 0; i < {jobs}; i++) Promise.resolve(i).then(() => {{}});"),
                host,
            )
            .expect("queue jobs");
        let ran = drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
        assert_eq!(ran, jobs);
    }

    #[test]
    fn job_queue_starts_empty_and_wraps_u32_head_across_growth() {
        let mut queue = super::JobQueue::new();
        assert_eq!(queue.capacity(), 0);
        assert_eq!(super::JobQueue::default().capacity(), 0);
        assert_eq!(queue.clone().capacity(), 0);

        let job = |i: u32| {
            super::Job::report_rejection(crate::value::ObjectId::from_raw(i + 1).expect("id"))
        };
        queue.push_back(job(0));
        assert_eq!(queue.pop_front(), Some(job(0)));
        queue.head = u32::MAX - 3;
        for i in 0..6 {
            queue.push_back(job(i));
        }
        for i in 0..2 {
            assert_eq!(queue.pop_front(), Some(job(i)));
        }
        for i in 6..24 {
            queue.push_back(job(i));
        }
        assert_eq!(queue.len(), 22);
        assert_eq!(queue.peek_ahead(0), Some(&job(2)));
        assert_eq!(queue.peek_ahead(21), Some(&job(23)));
        assert_eq!(queue.peek_ahead(22), None);
        let seen: alloc::vec::Vec<_> = queue.iter().copied().collect();
        assert_eq!(seen.len(), 22);
        for (offset, actual) in seen.into_iter().enumerate() {
            assert_eq!(actual, job((offset + 2) as u32));
        }
        for i in 2..24 {
            assert_eq!(queue.pop_front(), Some(job(i)));
        }
        assert!(queue.is_empty());
        queue.shrink_to_fit();
        assert_eq!(queue.capacity(), 0);
    }
}
