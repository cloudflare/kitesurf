// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn advance_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    op: GenOp,
    sent: Value,
    guarded: bool,
) -> Stop {
    let outcome = if guarded && vm.frames.len() < crate::vm::frame::MAX_CALL_DEPTH {
        step_frame(vm, host, generator, op, sent, true)
    } else {
        VmRunGuard::run(vm, |vm| step_frame(vm, host, generator, op, sent, false))
    };
    let value = match outcome {
        Ok(Ok(value)) => value,
        Ok(Err(reason)) => return Stop::Throw(reason),
        Err(error) => return Stop::Throw(caught_value(vm, &error)),
    };
    let payload = vm.heap.kind_payload_of(generator).1;
    match suspension(vm, payload) {
        None => Stop::Return(value),
        Some(Suspension::Await) => Stop::Await(take_yielded(vm, payload)),
        Some(Suspension::Yield) => Stop::Yield(take_yielded(vm, payload)),
        Some(Suspension::Delegated) => Stop::Delegated(take_yielded(vm, payload)),
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn fail_for_await_step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    reaction: Reaction,
    stack_overflow: bool,
) {
    let error = if stack_overflow {
        stack_error()
    } else {
        crate::vm::exception::fuel_error()
    };
    let reason = caught_value(vm, &error);
    vm.root_temp(reason);
    enqueue_reaction(vm, host, reaction, Err(reason));
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn finish_delegated(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    value: Value,
) -> Option<(GenOp, Value)> {
    vm.root_temp(value);
    settle_request(vm, host, generator, Ok(value), false);
    match next_waiting(vm, host, generator) {
        Waiting::Resume(op, sent) => Some((op, sent)),
        Waiting::Wait => None,
        Waiting::Done => {
            set_state(vm, generator, AsyncState::SuspendedYield);
            None
        }
        Waiting::Failed(reason) => {
            finish_body(vm, host, generator, Err(reason));
            None
        }
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn finish_yield_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    value: Value,
    popped: Option<(AsyncTarget, bool)>,
    guarded: bool,
) {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(generator));
    vm.root_temp(value);
    if let Some((target, _)) = popped {
        deliver_target(vm, host, target, Ok(value), false);
    }
    match next_waiting(vm, host, generator) {
        Waiting::Resume(op, sent) => drive(vm, host, generator, op, sent, guarded),
        Waiting::Wait => {}
        Waiting::Done => set_state(vm, generator, AsyncState::SuspendedYield),
        Waiting::Failed(reason) => finish_body(vm, host, generator, Err(reason)),
    }
    vm.exit_roots(base);
}

/// Answers what is left once the body has ended. Only `return` can wait here, because its
/// operand is awaited even though no code is left to see it.
#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn drain(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, generator: ObjectId) {
    loop {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(generator));
        let Some(completion) = first_completion(vm, generator) else {
            let payload = vm.heap.kind_payload_of(generator).1;
            if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
                data.saved = Vec::new();
                data.extra = None;
            }
            vm.exit_roots(base);
            return;
        };
        let outcome = match vm.charge_work(NATIVE_WORK_PER_STEP) {
            Err(error) => {
                let reason = caught_value(vm, &error);
                vm.root_temp(reason);
                Err(reason)
            }
            Ok(()) => match completion {
                Completion::Normal(_) => Ok(Value::UNDEFINED),
                Completion::Throw(reason) => {
                    vm.root_temp(reason);
                    Err(reason)
                }
                Completion::Return(value) => {
                    vm.root_temp(value);
                    match wait_for(vm, host, generator, AsyncStage::Drain, value) {
                        Ok(()) => {
                            vm.exit_roots(base);
                            return;
                        }
                        Err(reason) => Err(reason),
                    }
                }
            },
        };
        settle_request(vm, host, generator, outcome, true);
        vm.exit_roots(base);
    }
}
