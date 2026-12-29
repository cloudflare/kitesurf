use super::resume::{close_captured, reopen_captured, write_resume_value};
use crate::vm::ext::error_outcome;
fn waiting_at(vm: &mut Vm, frame: CallFrame) -> Option<Waiting> {
    let dst = base as usize + usize::from(ret_dst);
    if dst >= vm.regs.len() {
        return None;
    }
        vm.regs[dst] = Value::UNDEFINED;
    vm.regs[dst] = value;
    if vm.is_terminated() {
        vm.pending_throw = None;
        return Turn::Throw(Value::UNDEFINED);
    }
/// Runs bytecode until it returns or suspends, with the packed suspend request.
fn run_until_suspend(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> (Value, u32) {
    (value, core::mem::replace(&mut vm.await_suspend, 0))
}

/// Runs the top frame until the function ends or waits. `callers` is the number of frames
/// below it, so one more than that afterwards means that it waits.
fn run(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, callers: usize, task: Option<Task>) -> Turn {
    let (value, packed) = run_until_suspend(vm, host);
    if vm.has_failure() {
    let Some(frame) = vm.frames.last().copied() else {
        return failure(vm, callers);
    };
    if vm.is_terminated() {
        let _ = crate::vm::exception::unwind_terminated(vm);
        return ExtOutcome::Unhandled;
    }
            mark_write = super::resume::set_position(data, closure, pc, argc, reg);
        mark_write = super::resume::set_position(data, closure, pc, argc, reg);
#[optimize(size)]
fn unpark_error(vm: &mut Vm) -> JsError {
    vm.pending_error
        .unwrap_or_else(|| internal_error("async function is not waiting"))
}

fn settle_unpark_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, task: Task) {
    let error = unpark_error(vm);
    if vm.has_failure() {
        return Err(internal_error("closure has no chunk"));
        if let Some(error) = vm.terminated_error() {
            return Err(error);
        }
        let promise = finish(vm, host, None, turn, false);
        if let Some(error) = vm.terminated_error() {
            return Err(error);
        }
        Ok(Value::from_object(promise))
