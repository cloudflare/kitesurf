use crate::vm::{NATIVE_WORK_PER_STEP, VmRunGuard, caught_value};
#[optimize(size)]
        super::resume::write_resume_value(&mut vm.regs, base, reg_end, reg, sent);
        mark_write = value.is_gc_managed() || !saved_upvalues.is_empty();
        mark_write |= super::resume::set_position(&mut data, closure, resume_pc, argc, dest_reg);
        mark_write |= super::resume::save_registers(&mut data, registers);
            if data.saved.len() == registers.len() && data.extra.is_some() {
                mark_write = value.is_gc_managed();
                mark_write |= super::resume::set_position(data, closure, resume_pc, argc, dest_reg);
                let extra = data.extra_mut();
/// What a waited request is doing when the loop looks at the queue again.
enum Waiting {
    Resume(GenOp, Value),
    Wait,
    Done,
}

/// Takes the next waiting request after a settled yield. The promise for it stays queued
/// until the body yields again or ends, so a nested call still sees it at the front.
fn next_waiting(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, generator: ObjectId) -> Waiting {
    let Some(completion) = first_completion(vm, generator) else {
        return Waiting::Done;
    };
    if vm.charge_work(NATIVE_WORK_PER_STEP).is_err() {
        return Waiting::Done;
    }
    set_state(vm, generator, AsyncState::Executing);
    match completion {
        Completion::Normal(value) => Waiting::Resume(GenOp::Next, value),
        Completion::Throw(reason) => Waiting::Resume(GenOp::Throw, reason),
        Completion::Return(value) => {
            match wait_for(vm, host, generator, AsyncStage::Return, value) {
                Ok(()) => Waiting::Wait,
                Err(reason) => Waiting::Resume(GenOp::Throw, reason),
            }
        }
    }
}

/// Runs the body and the requests it answers in one loop, so a delegation that yields
/// through many queued requests uses no stack for them. Each round has its own roots.
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(generator));
        let stop = try_step_plain(vm, host, generator, op, sent, guarded)
            .unwrap_or_else(|| advance_slow(vm, host, generator, op, sent, guarded));
        if vm.is_terminated() {
            vm.exit_roots(base);
            return;
        }
        let next = match stop {
            }
        vm.exit_roots(base);
        match next {
            None => return,
        }
    if vm.frames.len() + *hops >= crate::vm::frame::MAX_CALL_DEPTH {
        fail_for_await_step(vm, host, reaction);
        return None;
    }
    if vm.charge_one_step().is_err() {
                data.saved = Vec::new();
                data.extra = None;
                }
        (_, Err(reason)) => drive(vm, host, generator, GenOp::Throw, reason, guarded),
        (AsyncStage::Body, Ok(value)) => drive(vm, host, generator, GenOp::Next, value, guarded),
            drive(vm, host, generator, GenOp::Return, value, guarded)
            set_state(vm, generator, AsyncState::Executing);
            match completion {
                Completion::Normal(value) => drive(vm, host, generator, GenOp::Next, value, false),
                Completion::Throw(reason) => {
                    drive(vm, host, generator, GenOp::Throw, reason, false)
                }
                Completion::Return(value) => {
                    if let Err(reason) = wait_for(vm, host, generator, AsyncStage::Return, value) {
                        drive(vm, host, generator, GenOp::Throw, reason, false);
                    }
                }
            }
            if state != AsyncState::Completed {
                add_request(
                    vm,
                    host,
                    generator,
                    AsyncRequest {
                        completion,
                    },
                );
                if let Some(error) = vm.terminated_error() {
                    return Err(error);
                }
                let error = type_error("AsyncGenerator method called on incompatible receiver");
                let reason = caught_value(vm, &error);
