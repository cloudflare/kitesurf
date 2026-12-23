// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async generator `yield*` delegation phases and their suspended awaits.

use super::gen_impl::*;
use super::*;
use crate::heap::data::{GEN_FLAG_ASYNC, GEN_FLAG_AWAITING, GEN_FLAG_YIELDSTAR, GEN_PHASE_SHIFT};

/// What an async delegation is waiting for while the generator is suspended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DelegatePhase {
    None,
    NextResult,
    ReturnResult,
    ReturnMissing,
    ThrowResult,
    ThrowCloseResult,
}

impl DelegatePhase {
    pub(super) fn code(self) -> u8 {
        match self {
            Self::None => 0,
            Self::NextResult => 2,
            Self::ReturnResult => 3,
            Self::ReturnMissing => 4,
            Self::ThrowResult => 5,
            Self::ThrowCloseResult => 6,
        }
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

/// Starts `yield*` for an async generator and returns the raw value to await.
pub(super) fn start_delegation_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<(Value, Value, Value), StepError> {
    let (iterator, next) = iterator_from(vm, host, value, true)?;
    let base = vm.enter_roots();
    vm.root_temp(iterator);
    vm.root_temp(next);
    let outcome = (|| {
        let result = user_call(vm, host, next, iterator, &[Value::UNDEFINED])?;
        Ok((iterator, next, result))
    })();
    vm.exit_roots(base);
    outcome
}

pub(super) fn delegate_op_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    meta: &GenMeta,
    op: GenOp,
    sent: Value,
) -> Result<Delegation, StepError> {
    let base = vm.enter_roots();
    vm.root_temp(meta.delegate);
    vm.root_temp(meta.next);
    vm.root_temp(sent);
    let outcome = (|| match op {
        GenOp::Next => {
            let result = user_call(vm, host, meta.next, meta.delegate, &[sent])?;
            vm.root_temp(result);
            Ok(Delegation::Await {
                phase: DelegatePhase::NextResult,
                value: result,
            })
        }
        GenOp::Return => {
            let key = crate::builtins::sval(vm, "return");
            let method = user_get(vm, host, meta.delegate, key)?;
            if method.is_undefined() || method.is_null() {
                Ok(Delegation::Await {
                    phase: DelegatePhase::ReturnMissing,
                    value: sent,
                })
            } else {
                let result = user_call(vm, host, method, meta.delegate, &[sent])?;
                vm.root_temp(result);
                Ok(Delegation::Await {
                    phase: DelegatePhase::ReturnResult,
                    value: result,
                })
            }
        }
        GenOp::Throw => {
            let key = crate::builtins::sval(vm, "throw");
            let method = user_get(vm, host, meta.delegate, key)?;
            if method.is_undefined() || method.is_null() {
                let rkey = crate::builtins::sval(vm, "return");
                let ret = user_get(vm, host, meta.delegate, rkey)?;
                if ret.is_undefined() || ret.is_null() {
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
            let result = user_call(vm, host, method, meta.delegate, &[sent])?;
            vm.root_temp(result);
            Ok(Delegation::Await {
                phase: DelegatePhase::ThrowResult,
                value: result,
            })
        }
    })();
    vm.exit_roots(base);
    outcome
}

pub(super) fn suspend_await(
    vm: &mut Vm,
    payload: u32,
    phase: DelegatePhase,
    value: Value,
) -> Result<Result<Value, Value>, JsError> {
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::SuspendedYield;
        data.flags = (data.flags & GEN_FLAG_ASYNC)
            | (phase.code() << GEN_PHASE_SHIFT)
            | GEN_FLAG_AWAITING
            | GEN_FLAG_YIELDSTAR;
        data.extra_mut().yielded = value;
    }
    Ok(Ok(Value::UNDEFINED))
}

fn process_result(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    result: Value,
) -> Result<StepResult, StepError> {
    let base = vm.enter_roots();
    vm.root_temp(result);
    let outcome = (|| {
        if !result.is_object() {
            return Err(StepError::Error(type_error(
                "iterator result is not an object",
            )));
        }
        let done_key = crate::builtins::sval(vm, "done");
        let done = user_get(vm, host, result, done_key)?;
        let value_key = crate::builtins::sval(vm, "value");
        let value = user_get(vm, host, result, value_key)?;
        if ops::to_boolean(vm, done) {
            Ok(StepResult::Done(value))
        } else {
            Ok(StepResult::Yield(value))
        }
    })();
    vm.exit_roots(base);
    outcome
}

#[allow(clippy::too_many_arguments)]
fn inject_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    gen_id: ObjectId,
    payload: u32,
    saved: Vec<Value>,
    body: GenBody,
    meta: GenMeta,
    error: StepError,
) -> Result<Result<Value, Value>, JsError> {
    resume_generator_body(
        vm,
        host,
        gen_id,
        payload,
        saved,
        body,
        meta,
        None,
        Some(error),
        false,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn resume_with_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    gen_id: ObjectId,
    payload: u32,
    saved: Vec<Value>,
    body: GenBody,
    meta: GenMeta,
    value: Value,
) -> Result<Result<Value, Value>, JsError> {
    resume_generator_body(
        vm,
        host,
        gen_id,
        payload,
        saved,
        body,
        meta,
        Some(value),
        None,
        true,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_return(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    gen_id: ObjectId,
    payload: u32,
    saved: Vec<Value>,
    body: GenBody,
    mut meta: GenMeta,
    value: Value,
) -> Result<Result<Value, Value>, JsError> {
    if meta.reg & YIELD_RETURN_PATH == 0 {
        complete_generator(vm, payload);
        return Ok(Ok(value));
    }
    meta.pc += 1;
    resume_generator_body(
        vm,
        host,
        gen_id,
        payload,
        saved,
        body,
        meta,
        Some(value),
        None,
        true,
        false,
    )
}

fn yield_delegate(
    vm: &mut Vm,
    payload: u32,
    value: Value,
) -> Result<Result<Value, Value>, JsError> {
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::SuspendedYield;
        data.flags = (data.flags & GEN_FLAG_ASYNC) | GEN_FLAG_YIELDSTAR;
        data.extra_mut().yielded = value;
    }
    Ok(Ok(Value::UNDEFINED))
}

fn internal_error(message: &str) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

/// Takes the saved registers only when the body resumes or ends. While a result getter runs,
/// the generator still owns them, so a collection keeps them alive.
fn take_saved(vm: &mut Vm, payload: u32) -> Vec<Value> {
    vm.heap
        .generators
        .get_raw_mut(payload)
        .map(|mut data| core::mem::take(&mut data.saved))
        .unwrap_or_default()
}

fn fail_generator(vm: &mut Vm, payload: u32, message: &str) -> JsError {
    complete_generator(vm, payload);
    internal_error(message)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resume_phase(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    gen_id: ObjectId,
    payload: u32,
    body: GenBody,
    mut meta: GenMeta,
    op: GenOp,
    sent: Value,
) -> Result<Result<Value, Value>, JsError> {
    let base = vm.enter_roots();
    vm.root_temp(sent);
    let outcome = (|| -> Result<Result<Value, Value>, JsError> {
        let phase = meta.phase;
        meta.phase = DelegatePhase::None;
        meta.awaiting = false;
        if op == GenOp::Throw {
            let saved = take_saved(vm, payload);
            return inject_error(
                vm,
                host,
                gen_id,
                payload,
                saved,
                body,
                meta,
                StepError::Thrown(sent),
            );
        }
        match phase {
            DelegatePhase::NextResult | DelegatePhase::ThrowResult => {
                match process_result(vm, host, sent) {
                    Ok(StepResult::Done(value)) => {
                        vm.root_temp(value);
                        let saved = take_saved(vm, payload);
                        resume_with_value(vm, host, gen_id, payload, saved, body, meta, value)
                    }
                    Ok(StepResult::Yield(value)) => yield_delegate(vm, payload, value),
                    Ok(StepResult::Raw(_)) => Err(fail_generator(
                        vm,
                        payload,
                        "async delegation result is raw",
                    )),
                    Err(error) => {
                        let saved = take_saved(vm, payload);
                        inject_error(vm, host, gen_id, payload, saved, body, meta, error)
                    }
                }
            }
            DelegatePhase::ReturnResult => match process_result(vm, host, sent) {
                Ok(StepResult::Done(value)) => {
                    vm.root_temp(value);
                    let saved = take_saved(vm, payload);
                    finish_return(vm, host, gen_id, payload, saved, body, meta, value)
                }
                Ok(StepResult::Yield(value)) => yield_delegate(vm, payload, value),
                Ok(StepResult::Raw(_)) => Err(fail_generator(
                    vm,
                    payload,
                    "async delegation result is raw",
                )),
                Err(error) => {
                    let saved = take_saved(vm, payload);
                    inject_error(vm, host, gen_id, payload, saved, body, meta, error)
                }
            },
            DelegatePhase::ReturnMissing => {
                let saved = take_saved(vm, payload);
                finish_return(vm, host, gen_id, payload, saved, body, meta, sent)
            }
            DelegatePhase::ThrowCloseResult => {
                let error = if sent.is_object() {
                    type_error("iterator does not have a throw method")
                } else {
                    type_error("iterator return result is not an object")
                };
                let saved = take_saved(vm, payload);
                inject_error(
                    vm,
                    host,
                    gen_id,
                    payload,
                    saved,
                    body,
                    meta,
                    StepError::Error(error),
                )
            }
            DelegatePhase::None => Err(fail_generator(
                vm,
                payload,
                "async delegation phase is missing",
            )),
        }
    })();
    vm.exit_roots(base);
    outcome
}

#[cfg(test)]
mod tests;
