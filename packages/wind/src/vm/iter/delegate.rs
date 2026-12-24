// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async generator `yield*` delegation phases and their suspended awaits.

use super::gen_impl::*;
use super::*;
use crate::builtins::with_roots;
use crate::heap::data::{GEN_FLAG_ASYNC, GEN_FLAG_AWAITING, GEN_FLAG_YIELDSTAR, GEN_PHASE_SHIFT};

/// What an async delegation is waiting for while the generator is suspended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DelegatePhase {
    None = 0,
    NextResult = 2,
    ReturnResult = 3,
    ReturnMissing = 4,
    ThrowResult = 5,
    ThrowCloseResult = 6,
}

impl DelegatePhase {
    pub(super) fn code(self) -> u8 {
        self as u8
    }

    pub(super) fn from_code(code: u8) -> Self {
        match code {
            2 => Self::NextResult,
            3 => Self::ReturnResult,
            4 => Self::ReturnMissing,
            5 => Self::ThrowResult,
            6 => Self::ThrowCloseResult,
            _ => Self::None,
        }
    }
}

fn delegate_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Result<Value, StepError> {
    let key = crate::builtins::sval(vm, name);
    user_get(vm, host, obj, key)
}

#[optimize(size)]
pub(super) fn delegate_op(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    meta: &GenMeta,
    op: GenOp,
    sent: Value,
    async_gen: bool,
) -> Result<Delegation, StepError> {
    let base = vm.enter_roots();
    vm.root_temp(meta.delegate);
    vm.root_temp(meta.next);
    vm.root_temp(sent);
    let outcome = (|| {
        let (result, complete) = match op {
            GenOp::Next => (
                user_call(vm, host, meta.next, meta.delegate, &[sent])?,
                false,
            ),
            GenOp::Return => {
                let method = delegate_method(vm, host, meta.delegate, "return")?;
                if method.is_nullish() {
                    return Ok(if async_gen {
                        Delegation::Await {
                            phase: DelegatePhase::ReturnMissing,
                            value: sent,
                        }
                    } else {
                        Delegation::CompleteReturn(sent)
                    });
                }
                (user_call(vm, host, method, meta.delegate, &[sent])?, true)
            }
            GenOp::Throw => {
                let method = delegate_method(vm, host, meta.delegate, "throw")?;
                if method.is_nullish() {
                    let ret = delegate_method(vm, host, meta.delegate, "return")?;
                    if async_gen {
                        if ret.is_nullish() {
                            return Err(StepError::Error(type_error(
                                "iterator does not have a throw method",
                            )));
                        }
                        let result = user_call(vm, host, ret, meta.delegate, &[])?;
                        vm.root_temp(result);
                        return Ok(Delegation::Await {
                            phase: DelegatePhase::ThrowCloseResult,
                            value: result,
                        });
                    }
                    if !ret.is_nullish() {
                        let r = user_call(vm, host, ret, meta.delegate, &[])?;
                        if !r.is_object() {
                            return Err(StepError::Error(type_error(
                                "iterator return result is not an object",
                            )));
                        }
                    }
                    return Err(StepError::Error(type_error(
                        "iterator does not have a throw method",
                    )));
                }
                (user_call(vm, host, method, meta.delegate, &[sent])?, false)
            }
        };
        vm.root_temp(result);
        if async_gen {
            let phase = match op {
                GenOp::Next => DelegatePhase::NextResult,
                GenOp::Return => DelegatePhase::ReturnResult,
                GenOp::Throw => DelegatePhase::ThrowResult,
            };
            return Ok(Delegation::Await {
                phase,
                value: result,
            });
        }
        match step_result(vm, host, result, false)? {
            StepResult::Done(v) => Ok(if complete {
                Delegation::CompleteReturn(v)
            } else {
                Delegation::ResumeBody(v)
            }),
            StepResult::Raw(r) => Ok(Delegation::Yield(r)),
            StepResult::Yield(_) => unreachable!(),
        }
    })();
    vm.exit_roots(base);
    outcome
}

#[optimize(size)]
pub(super) fn suspend_await(
    vm: &mut Vm,
    payload: u32,
    phase: DelegatePhase,
    value: Value,
) -> Result<Result<Value, Value>, JsError> {
    let set = (phase.code() << GEN_PHASE_SHIFT) | GEN_FLAG_AWAITING | GEN_FLAG_YIELDSTAR;
    suspend_flags(vm, payload, GEN_FLAG_ASYNC, set, value);
    Ok(Ok(Value::UNDEFINED))
}

#[inline(never)]
#[optimize(size)]
fn inject_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    run: BodyRun,
    saved: Vec<Value>,
    error: StepError,
) -> Result<Result<Value, Value>, JsError> {
    resume_generator_body(vm, host, run, saved, None, Some(error), false, false)
}

#[inline(never)]
#[optimize(size)]
fn resume_with_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    run: BodyRun,
    saved: Vec<Value>,
    value: Value,
) -> Result<Result<Value, Value>, JsError> {
    resume_generator_body(vm, host, run, saved, Some(value), None, true, false)
}

#[inline(never)]
#[optimize(size)]
fn finish_return(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mut run: BodyRun,
    saved: Vec<Value>,
    value: Value,
) -> Result<Result<Value, Value>, JsError> {
    if run.meta.reg & YIELD_RETURN_PATH == 0 {
        complete_generator(vm, run.payload);
        return Ok(Ok(value));
    }
    run.meta.pc += 1;
    resume_with_value(vm, host, run, saved, value)
}

#[optimize(size)]
fn yield_delegate(
    vm: &mut Vm,
    payload: u32,
    value: Value,
) -> Result<Result<Value, Value>, JsError> {
    suspend_flags(vm, payload, GEN_FLAG_ASYNC, GEN_FLAG_YIELDSTAR, value);
    Ok(Ok(Value::UNDEFINED))
}

fn fail_generator(vm: &mut Vm, payload: u32, message: &str) -> JsError {
    complete_generator(vm, payload);
    internal_error(message)
}

#[optimize(size)]
pub(super) fn resume_phase(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mut run: BodyRun,
    op: GenOp,
    sent: Value,
) -> Result<Result<Value, Value>, JsError> {
    with_roots(vm, |vm| {
        vm.root_temp(sent);
        let payload = run.payload;
        let phase = run.meta.phase;
        run.meta.phase = DelegatePhase::None;
        run.meta.awaiting = false;
        if op == GenOp::Throw {
            let saved = take_saved(vm, payload);
            return inject_error(vm, host, run, saved, StepError::Thrown(sent));
        }
        match phase {
            DelegatePhase::NextResult
            | DelegatePhase::ThrowResult
            | DelegatePhase::ReturnResult => {
                let returning = phase == DelegatePhase::ReturnResult;
                match step_result(vm, host, sent, true) {
                    Ok(StepResult::Done(value)) => {
                        vm.root_temp(value);
                        let saved = take_saved(vm, payload);
                        if returning {
                            finish_return(vm, host, run, saved, value)
                        } else {
                            resume_with_value(vm, host, run, saved, value)
                        }
                    }
                    Ok(StepResult::Yield(value)) => yield_delegate(vm, payload, value),
                    Ok(StepResult::Raw(_)) => Err(fail_generator(
                        vm,
                        payload,
                        "async delegation result is raw",
                    )),
                    Err(error) => {
                        let saved = take_saved(vm, payload);
                        inject_error(vm, host, run, saved, error)
                    }
                }
            }
            DelegatePhase::ReturnMissing => {
                let saved = take_saved(vm, payload);
                finish_return(vm, host, run, saved, sent)
            }
            DelegatePhase::ThrowCloseResult => {
                let message = if sent.is_object() {
                    "iterator does not have a throw method"
                } else {
                    "iterator return result is not an object"
                };
                let saved = take_saved(vm, payload);
                inject_error(vm, host, run, saved, StepError::Error(type_error(message)))
            }
            DelegatePhase::None => Err(fail_generator(
                vm,
                payload,
                "async delegation phase is missing",
            )),
        }
    })
}

#[cfg(test)]
mod tests;
