// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Makes a waiting function the top frame again and returns the register for the awaited
/// value. The record keeps its list, since most functions that wait do so more than once.
#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn unpark_push_slow(
    vm: &mut Vm,
    closure: ObjectId,
    base: usize,
    pc: u32,
    argc: u16,
    flags: u16,
) -> Option<u32> {
    let chunk = crate::vm::upvalue::closure_chunk_of_id(vm, closure);
    if let Some(chunk) = chunk
        && let Err(error) = vm.ensure_resident(chunk)
    {
        vm.pending_error = Some(error);
        return None;
    }
    let place = Place {
        pc,
        flags,
        ..Place::new(base, usize::from(argc))
    };
    let Some(frame) = push_suspended(vm, closure, place) else {
        vm.pending_error = Some(internal_error("chunk is not resident"));
        return None;
    };
    Some(frame.reg_end())
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn fail_not_waiting(vm: &mut Vm) -> Option<u64> {
    vm.pending_error = Some(internal_error("async function is not waiting"));
    None
}

/// Settles the promise of a function that has ended, or subscribes one that waits. The caller
/// has opened a root frame that holds `task`, and gets the promise.
#[optimize(size)]
pub(super) fn finish(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    task: Option<Task>,
    turn: Turn,
    guarded: bool,
) -> ObjectId {
    let outcome = match turn {
        Turn::Wait(Task { record, promise }, operand) => {
            let reaction = Reaction::Await {
                frame: record,
                promise,
            };
            wait_for(vm, host, operand, reaction);
            return promise;
        }
        Turn::ForAwait(Task { record, promise }, inner) => {
            super::async_gen::step_for_await(
                vm,
                host,
                inner,
                Reaction::Await {
                    frame: record,
                    promise,
                },
                guarded,
            );
            return promise;
        }
        Turn::Return(value) => Ok(value),
        Turn::Throw(reason) => Err(reason),
    };
    finish_settled(vm, host, task, outcome)
}

#[inline(never)]
#[optimize(size)]
pub(super) fn finish_settled(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    task: Option<Task>,
    outcome: Result<Value, Value>,
) -> ObjectId {
    let (Ok(value) | Err(value)) = outcome;
    vm.root_temp(value);
    let promise = match task {
        Some(Task { record, promise }) => {
            // Free what the record holds now, before the next collection counts it as in use.
            // The generator is completed, so dropping its saved values adds no new references.
            let index = vm.heap.kind_payload_of(record).1;
            if let Some(mut data) = vm.heap.generators.get_raw_mut_removing(index) {
                *data = GeneratorData {
                    state: GeneratorState::Completed,
                    ..GeneratorData::default()
                };
            }
            promise
        }
        None => new_promise(vm),
    };
    vm.root_temp(Value::from_object(promise));
    match outcome {
        Ok(value) => resolve_promise(vm, host, promise, value),
        Err(reason) => reject_promise(vm, host, promise, reason),
    }
    promise
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn settle_stack_overflow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, task: Task) {
    let reason = caught_value(vm, &stack_error());
    finish_settled(vm, host, Some(task), Err(reason));
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn settle_failure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    task: Option<Task>,
    callers: usize,
) {
    let Turn::Throw(reason) = failure(vm, callers) else {
        unreachable!();
    };
    finish_settled(vm, host, task, Err(reason));
}

#[inline(always)]
pub(super) fn resume_async_fn_turn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    record: ObjectId,
    task: Option<Task>,
    outcome: Result<Value, Value>,
) -> Turn {
    let callers = vm.frames.len();
    let (base, reg) = match unpark(vm, record) {
        Some(packed) => ((packed & 0xFFFF_FFFF) as usize, (packed >> 32) as u16),
        None => {
            let error = unpark_error(vm);
            return Turn::Throw(caught_value(vm, &error));
        }
    };
    match outcome {
        Ok(value) => {
            let end = vm.regs.len();
            write_resume_value(&mut vm.regs, base, end, reg, value);
        }
        Err(reason) => {
            if !inject_throw(vm, reason) {
                return failure(vm, callers);
            }
        }
    }
    run(vm, host, callers, task)
}
