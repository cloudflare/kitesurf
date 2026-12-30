// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::gen_impl::{
    Delegation, GenBody, GenMeta, GenOp, StepError, closure_is_async, complete_generator,
    data_meta, done_result, gen_result, is_async_frame, resume_generator_body,
};
use super::*;

fn pending_result(vm: &mut Vm, meta: GenMeta) -> Result<Value, JsError> {
    if meta.yieldstar {
        return Ok(meta.yielded);
    }
    gen_result(vm, meta.yielded, false)
}
fn suspend_delegate(vm: &mut Vm, payload: u32, result: Value) -> Value {
    if let Some(mut d) = vm.heap.generators.get_raw_mut(payload) {
        d.state = GeneratorState::SuspendedYield;
        d.flags = (d.flags & !GEN_FLAG_INITIAL) | GEN_FLAG_YIELDSTAR;
        d.extra_mut().yielded = result;
    }
    result
}

pub(super) fn step_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    gen_id: ObjectId,
    op: GenOp,
    sent: Value,
    guarded: bool,
) -> Result<Result<Value, Value>, JsError> {
    if vm.parked_gen.is_some() {
        resume::spill_parked(vm);
    }
    let payload = vm.heap.kind_payload_of(gen_id).1;
    let (state, body, mut meta) = match vm.heap.generators.get_raw(payload) {
        Some(d) => (
            d.state,
            GenBody {
                closure: d.closure,
                argc: d.argc,
            },
            data_meta(d),
        ),
        None => return gen_result(vm, Value::UNDEFINED, true).map(Ok),
    };
    if state == GeneratorState::Completed {
        return match op {
            GenOp::Next => done_result(vm, payload, Value::UNDEFINED).map(Ok),
            GenOp::Return => done_result(vm, payload, sent).map(Ok),
            GenOp::Throw => Ok(Err(sent)),
        };
    }
    if state == GeneratorState::Executing {
        return Err(type_error("Generator is already running"));
    }
    let async_gen = closure_is_async(vm, body.closure);
    if async_gen && meta.phase != DelegatePhase::None {
        // The result getters can call this generator, which is running as far as the page can tell.
        // All ways to go on from here set another state.
        if let Some(mut d) = vm.heap.generators.get_raw_mut_same_bytes(payload) {
            d.state = GeneratorState::Executing;
        }
        return delegate::resume_phase(vm, host, gen_id, payload, body, meta, op, sent);
    }
    if meta.initial {
        return match op {
            GenOp::Next => {
                if let Some(mut d) = vm
                    .heap
                    .generators
                    .get_raw_mut_storing(payload, Value::UNDEFINED)
                {
                    d.flags &= !GEN_FLAG_INITIAL;
                }
                pending_result(vm, meta).map(Ok)
            }
            GenOp::Return => {
                complete_generator(vm, payload);
                gen_result(vm, sent, true).map(Ok)
            }
            GenOp::Throw => {
                complete_generator(vm, payload);
                Ok(Err(sent))
            }
        };
    }
    let mut deliver = None;
    let mut inject = None;
    let mut returning = None;
    let mut write_reg = state == GeneratorState::SuspendedYield;
    if meta.yieldstar && meta.delegate.is_object() {
        // The iterator can call this generator, which is running as far as the page can tell.
        // All ways to go on from here set another state.
        if let Some(mut d) = vm.heap.generators.get_raw_mut_same_bytes(payload) {
            d.state = GeneratorState::Executing;
        }
        match delegate::delegate_op(vm, host, &meta, op, sent, async_gen) {
            Ok(Delegation::Yield(r)) => return Ok(Ok(suspend_delegate(vm, payload, r))),
            Ok(Delegation::CompleteReturn(v)) => returning = Some(v),
            Ok(Delegation::ResumeBody(v)) => {
                deliver = Some(v);
                write_reg = true;
            }
            Ok(Delegation::Await { phase, value }) => {
                return delegate::suspend_await(vm, payload, phase, value);
            }
            Err(e) => {
                inject = Some(e);
                write_reg = false;
            }
        }
    } else {
        match op {
            GenOp::Next => {
                if state == GeneratorState::SuspendedYield {
                    deliver = Some(sent);
                }
            }
            GenOp::Return => returning = Some(sent),
            GenOp::Throw => {
                if state == GeneratorState::SuspendedStart {
                    complete_generator(vm, payload);
                    return Ok(Err(sent));
                }
                inject = Some(StepError::Thrown(sent));
                write_reg = false;
            }
        }
    }
    if let Some(value) = returning {
        if meta.reg & YIELD_RETURN_PATH == 0 {
            complete_generator(vm, payload);
            return done_result(vm, payload, value).map(Ok);
        }
        meta.pc += 1;
        deliver = Some(value);
    }
    // The steps above can run code of the page and a collection, which has to find the registers
    // in their place. From here on nothing does before the frame has them.
    resume_generator_body(
        vm, host, gen_id, payload, body, meta, deliver, inject, write_reg, guarded,
    )
}

/// Runs `next`, `return` or `throw` of a generator.
pub(crate) fn generator_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    op: GenOp,
) -> Result<Value, JsError> {
    let sent = args.first().copied().unwrap_or(Value::UNDEFINED);
    let base = vm.enter_roots();
    vm.root_temp(this);
    vm.root_temp(sent);
    // The frame that calls this may have a guard for its own loop, which says nothing about the
    // stack that another generator needs.
    let outcome = (|| {
        if vm.parked_gen.is_some() {
            resume::spill_parked(vm);
        }
        let gen_id = this
            .as_object()
            .filter(|id| vm.heap.kind_of(*id) == ObjectKind::Generator)
            .ok_or_else(|| type_error("Generator method called on incompatible receiver"))?;
        let payload = vm.heap.kind_payload_of(gen_id).1;
        if is_async_frame(vm, payload) {
            return Err(type_error(
                "Generator method called on incompatible receiver",
            ));
        }
        resume::open_array_delegate(vm, host, payload)?;
        step_frame(vm, host, gen_id, op, sent, false)
    })();
    vm.exit_roots(base);
    outcome?.map_err(|thrown| crate::vm::exception::thrown_to_error(vm, host, thrown))
}
