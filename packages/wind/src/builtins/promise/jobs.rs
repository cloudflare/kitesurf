// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The microtask queue. Promise jobs are records rather than closures, but they wait in the
//! same queue as `queueMicrotask` callbacks, because their order is visible to the page.

use std::collections::VecDeque;

use crate::builtins::object::is_callable;
use crate::builtins::{Host, R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::heap::{Reaction, ReactionTarget};
use crate::host::RejectionOp;
use crate::value::{ObjectId, Value};
use crate::vm::{NATIVE_WORK_PER_STEP, Vm};

use super::{reactions, state};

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

    #[optimize(size)]
    pub(crate) fn visit(self, visit: &mut dyn FnMut(Value)) {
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

#[inline]
pub(super) fn enqueue(vm: &mut Vm, host: Host<'_>, job: Job) {
    if host.queue_microtask(vm, job).is_none() {
        vm.microtasks.push_back(job);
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

fn run_callback(vm: &mut Vm, host: Host<'_>, callback: Value) -> R<()> {
    if !is_callable(vm, callback) {
        return Err(err(ErrorKind::TypeError, "microtask is not callable"));
    }
    vm.call_value(callback, Value::UNDEFINED, &[], host)?;
    Ok(())
}

#[inline(always)]
fn root_reaction(vm: &mut Vm, reaction: Reaction, rejected: bool) {
    match reaction {
        Reaction::Handlers {
            on_fulfilled,
            on_rejected,
            target,
        } => {
            let handler = if rejected { on_rejected } else { on_fulfilled };
            if let Some(handler) = handler {
                vm.root_temp(Value::from_object(handler));
            }
            root_target(vm, target);
        }
        Reaction::Adopt(promise) => vm.root_temp(Value::from_object(promise)),
        Reaction::Await { frame, promise } => {
            vm.root_temp(Value::from_object(frame));
            vm.root_temp(Value::from_object(promise));
        }
        Reaction::AsyncGenerator { generator, .. } => {
            vm.root_temp(Value::from_object(generator));
        }
        Reaction::Element { combinator, .. } => {
            vm.root_temp(Value::from_object(combinator));
        }
    }
}

#[inline(always)]
fn root_target(vm: &mut Vm, target: ReactionTarget) {
    match target {
        ReactionTarget::Promise(promise) => vm.root_temp(Value::from_object(promise)),
        ReactionTarget::Nothing => {}
        ReactionTarget::Functions { resolve, reject } => {
            vm.root_temp(Value::from_object(resolve));
            vm.root_temp(Value::from_object(reject));
        }
    }
}

// One whole step leaves the work remainder untouched, so only the fuel count moves.
#[inline(always)]
fn charge_step(vm: &mut Vm) -> R<()> {
    if vm.fuel == u64::MAX {
        return Ok(());
    }
    if vm.fuel > 1 {
        vm.fuel -= 1;
        return Ok(());
    }
    charge_step_slow(vm)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn charge_step_slow(vm: &mut Vm) -> R<()> {
    vm.charge_work(NATIVE_WORK_PER_STEP)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn run_report_rejection(vm: &mut Vm, host: Host<'_>, promise: ObjectId) -> R<()> {
    vm.root_temp(Value::from_object(promise));
    vm.safe_point(host);
    if state::note_unhandled(vm, promise) {
        host.on_promise_rejection(vm, promise, RejectionOp::Reject);
    }
    Ok(())
}

#[inline]
fn run_job_inner(vm: &mut Vm, host: Host<'_>, job: Job, guarded: bool) -> R<()> {
    match job.0 {
        Kind::Callback(callback) => {
            if callback.is_gc_managed() {
                vm.root_temp(callback);
            }
            vm.safe_point(host);
            run_callback(vm, host, callback)
        }
        Kind::React {
            reaction,
            rejected,
            result,
        } => {
            if result.is_gc_managed() {
                vm.root_temp(result);
            }
            root_reaction(vm, reaction, rejected);
            vm.safe_point(host);
            charge_step(vm)?;
            let outcome = if rejected { Err(result) } else { Ok(result) };
            reactions::run(vm, host, reaction, outcome, guarded)
        }
        Kind::CallThen {
            promise,
            thenable,
            then,
        } => {
            for id in [promise, thenable, then] {
                vm.root_temp(Value::from_object(id));
            }
            vm.safe_point(host);
            charge_step(vm)?;
            reactions::call_then(vm, host, promise, thenable, then);
            Ok(())
        }
        Kind::ReportRejection(promise) => run_report_rejection(vm, host, promise),
    }
}

/// Runs one job to its end. Promise jobs pay one step of fuel each, or a chain that keeps
/// extending itself would outlive the budget of the script that started it.
pub fn run_job(vm: &mut Vm, host: Host<'_>, job: Job) -> R<()> {
    with_roots(vm, |vm| run_job_inner(vm, host, job, false))
}

/// Drains queued promise and `queueMicrotask` jobs in FIFO order. An error ends the drain
/// and leaves the rest queued, so that the embedder can report it before it goes on.
pub fn drain_microtasks(vm: &mut Vm, host: Host<'_>, max_steps: usize) -> R<usize> {
    if max_steps == 0 || vm.microtasks.is_empty() {
        return Ok(0);
    }
    crate::vm::with_microtask_drain(vm, host, |vm, host, guarded| {
        let root_base = vm.heap.roots.len();
        let mut count = 0usize;
        while count < max_steps {
            let Some(job) = vm.microtasks.pop_front() else {
                break;
            };
            let outcome = run_job_inner(vm, host, job, guarded);
            vm.heap.roots.truncate(root_base);
            outcome?;
            count += 1;
        }
        if vm.microtasks.is_empty() && vm.microtasks.capacity() > 1024 {
            vm.microtasks.shrink_to_fit();
        }
        Ok(count)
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
