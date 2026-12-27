// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator steps and suspensions. Loops and generators run them once per value, so they are
//! apart from the instructions that share one large function.

use super::super::{ExtOutcome, iter, known_error, sign_extend_24};
use super::{ExtArgs, await_value, error_outcome, read_reg, set_dest};
use crate::compiler::bytecode::ExtOp;
use crate::host::HostHooks;
use crate::vm::Vm;

#[inline(never)]
#[optimize(size)]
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
        if args.payload >> 24 == 4 {
            if read_reg(vm, base, args.reg0()).is_undefined()
                && let Some(frame) = vm.frames.last().copied()
            {
                match crate::vm::arguments::create(vm, host, base, frame, 0) {
                    Ok(value) => set_dest(vm, base + usize::from(args.reg0()), value),
                    Err(error) => return error_outcome(vm, instr_pc, error),
                }
            }
            return ExtOutcome::Continue;
        }
        if args.payload >> 24 != 0 {
            return ExtOutcome::Continue;
        }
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
#[optimize(size)]
pub(super) fn unpack_array_op(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: ExtArgs,
    instr_pc: u32,
    pc: &mut u32,
    base: usize,
) -> ExtOutcome {
    match iter::builtin::unpack_array_builtin(vm, host, base, args.arg0, args.payload) {
        Ok(true) => {
            let delta = sign_extend_24(args.payload);
            if delta != 0 {
                *pc = (i64::from(instr_pc) + 2 + delta) as u32;
            }
            ExtOutcome::Continue
        }
        Ok(false) => {
            if sign_extend_24(args.payload) == 0
                && let Err(error) =
                    iter::protocol::unpack_array_slow(vm, host, base, args.arg0, args.payload)
            {
                return error_outcome(vm, instr_pc, error);
            }
            ExtOutcome::Continue
        }
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

#[inline(never)]
#[optimize(size)]
pub(super) fn yield_op(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    base: usize,
) -> ExtOutcome {
    if op == ExtOp::Await && iter::is_async_fn_frame(vm) {
        return iter::await_in_async_fn(
            vm,
            host,
            base,
            args.b0(),
            args.reg0(),
            (args.payload >> 8) as u8,
            instr_pc,
        );
    }
    let value = read_reg(vm, base, args.b0());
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
