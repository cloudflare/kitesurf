// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator steps and suspensions. Loops and generators run them once per value, so they are
//! apart from the instructions that share one large function.

use super::super::{ExtOutcome, iter, known_error, sign_extend_24};
use super::{ExtArgs, await_value, error_outcome, read_reg, set_dest};
use crate::compiler::bytecode::{ExtOp, suspend_in_use, suspend_into_temp, suspend_source};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

/// Clears the registers above those that a `yield` keeps. Every way of stopping saves the
/// registers of the frame, and the leftovers there would stay alive until the generator resumes.
#[inline(never)]
pub(super) fn clear_leftovers(vm: &mut Vm, base: usize, dest: u16, payload: u32) {
    let source = base + usize::from(suspend_source(payload));
    let dest = base + usize::from(dest as u8);
    if suspend_into_temp(payload)
        && dest != source
        && let Some(slot) = vm.regs.get_mut(dest)
    {
        *slot = Value::UNDEFINED;
    }
    let Some(frame) = vm.frames.last() else {
        return;
    };
    let Some(in_use) = suspend_in_use(payload) else {
        return;
    };
    let first = base + iter::first_unkept_register(usize::from(in_use), frame.argc());
    let end = (frame.reg_end() as usize).min(vm.regs.len());
    if let Some(leftovers) = vm.regs.get_mut(first..end) {
        leftovers.fill(Value::UNDEFINED);
    }
}

#[inline(never)]
pub(super) fn iterator_op(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    pc: &mut u32,
    base: usize,
) -> ExtOutcome {
    let regs = iter::BuiltinIter {
        value: base + usize::from(args.reg0()),
        iter: base + usize::from(args.arg0 >> 8),
    };
    if op == ExtOp::IterOpen {
        let source = read_reg(vm, base, args.reg0());
        if source.is_nullish() {
            let error = known_error::not_iterable(vm, instr_pc, source);
            return error_outcome(vm, instr_pc, error);
        }
    }
    match iter::run_builtin(vm, host, op, regs, instr_pc) {
        Ok(iter::Advanced::Skip) => {
            *pc = (i64::from(instr_pc) + 2 + sign_extend_24(args.payload)) as u32;
            ExtOutcome::Continue
        }
        Ok(iter::Advanced::Call) => ExtOutcome::Continue,
        Ok(iter::Advanced::Pushed) => ExtOutcome::Pushed,
        Ok(iter::Advanced::Unhandled) => ExtOutcome::Unhandled,
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

#[inline(never)]
pub(super) fn yield_op(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    base: usize,
) -> ExtOutcome {
    if op == ExtOp::Await && iter::is_async_fn_frame(vm) {
        return iter::await_in_async_fn(vm, host, base, args.reg0(), args.payload, instr_pc);
    }
    let value = read_reg(vm, base, args.b0());
    if op == ExtOp::YieldStar {
        clear_leftovers(vm, base, args.arg0, args.payload);
    }
    let dest = base + usize::from(args.reg0());
    if op == ExtOp::Await && iter::is_async_gen_frame(vm) {
        return iter::handle_await(vm, host, value, dest, args.arg0, instr_pc);
    }
    if op == ExtOp::Await {
        return match await_value(vm, host, value) {
            Ok(value) => {
                set_dest(vm, dest, value);
                ExtOutcome::Continue
            }
            Err(error) => error_outcome(vm, instr_pc, error),
        };
    }
    let delegate = op == ExtOp::YieldStar;
    iter::handle_yield(vm, host, value, dest, args.arg0, delegate, instr_pc)
}
