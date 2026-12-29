// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The microtask queue. Promise jobs are records rather than closures, but they wait in the
//! same queue as `queueMicrotask` callbacks, because their order is visible to the page.

use alloc::collections::VecDeque;

use crate::builtins::object::is_callable;
use crate::builtins::{Host, R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::heap::promise::PROMISE_INLINE_FULFILLED;
use crate::heap::{ObjectKind, Reaction, ReactionTarget};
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
    if vm.microtasks.len() == vm.microtasks.capacity() {
        reserve_microtask_room(vm);
    }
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
}

impl Drop for ActiveJobGuard<'_> {
    fn drop(&mut self) {
        self.vm.active_job = self.prev;
        self.vm.skip_host_microtask = self.prev_skip;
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
    let guard = ActiveJobGuard {
        vm,
        prev,
        prev_skip,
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
        state::settle_fulfilled(vm, host, promise, result);
        return;
    }
    if let Some(id) = result.as_object()
        && id != promise
        && crate::vm::lookup_data(vm, id, vm.atom_then).is_some_and(|t| !t.is_object())
    {
        state::settle_fulfilled(vm, host, promise, result);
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
fn run_react(
    vm: &mut Vm,
    host: Host<'_>,
    reaction: Reaction,
    rejected: bool,
    result: Value,
    root_base: usize,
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
            )?;
        }
        Reaction::Await { frame, promise } => {
            vm.charge_one_step()?;
            run_await_job(vm, host, frame, promise, rejected, result, root_base);
        }
        Reaction::AsyncGenerator { generator, stage } => {
            vm.charge_one_step()?;
            run_async_generator_job(vm, host, generator, stage, rejected, result, root_base);
        }
        Reaction::Element { combinator, index } => {
            vm.charge_one_step()?;
            run_element_job(vm, host, combinator, index, rejected, result, root_base);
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
) -> R<()> {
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
    let outcome = crate::vm::call_reaction_handler_slot(vm, host, handler, value);
    if vm.is_terminated() {
        vm.heap.roots.truncate(root_base);
        return Err(drain_failure_cold(vm));
    }
    settle_handler_outcome(vm, host, derived, outcome);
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
        Ok(res) if !res.is_object() => state::settle_fulfilled(vm, host, derived, res),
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
        state::settle_fulfilled(vm, host, derived, res);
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

fn run_await_job(
    vm: &mut Vm,
    host: Host<'_>,
    frame: ObjectId,
    promise: ObjectId,
    rejected: bool,
    result: Value,
    root_base: usize,
) {
    vm.root_temp(Value::from_object(frame));
    vm.root_temp(Value::from_object(promise));
    if result.is_gc_managed() {
        vm.root_temp(result);
    }
    crate::vm::resume_async_fn(vm, host, frame, promise, rejected, result, true);
    vm.heap.roots.truncate(root_base);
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
fn drain_slot(vm: &mut Vm, host: Host<'_>, max_steps: usize) -> R<usize> {
    let root_base = vm.heap.roots.len();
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
        let Some(front) = vm.microtasks.front() else {
            break;
        };
        match &front.0 {
            Kind::CallThen {
                promise,
                thenable,
                then,
            } => {
                let (promise, thenable, then) = (*promise, *thenable, *then);
                let _ = vm.microtasks.pop_front();
                call_then_job(vm, host, promise, thenable, then, root_base)?;
            }
            Kind::React {
                reaction,
                rejected,
                result,
            } => {
                let (reaction, rejected, result) = (*reaction, *rejected, *result);
                let _ = vm.microtasks.pop_front();
                run_react(vm, host, reaction, rejected, result, root_base)?;
            }
            Kind::Callback(_) | Kind::ReportRejection(_) => {
                let job = *front;
                let _ = vm.microtasks.pop_front();
                run_cold_job(vm, host, job, root_base)?;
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
        vm.skip_host_microtask = !host.queues_microtasks();
        let guard = ActiveJobGuard {
            vm,
            prev,
            prev_skip,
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
        self.host_microtasks.push_back(job);
    }

    /// Pops the oldest accepted microtask for the embedder callback to run. Whatever the job
    /// refers to is no longer a root until `run_job` gets it.
    pub fn pop_host_microtask(&mut self) -> Option<Job> {
        next_job(&mut self.host_microtasks)
    }

    /// Drops the newest accepted job when the embedder could not schedule it. Any other job
    /// at the end of the queue belongs to code that ran in between.
    pub fn drop_last_host_microtask(&mut self, job: Job) {
        if self.host_microtasks.back() == Some(&job) {
            self.host_microtasks.pop_back();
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
}
