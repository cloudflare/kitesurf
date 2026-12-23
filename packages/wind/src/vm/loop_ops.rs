// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instructions with their own number behind `Ext` that short loops run all the time. They stay
//! in the running function, so the interpreter loop can go on without looking anything up.

use core::num::NonZeroI32;

use super::{Vm, iter, ops, upvalue};
use crate::compiler::bytecode::{ExtOp, decode_a, decode_bx};
use crate::value::Value;

const STEP_TWO: NonZeroI32 = NonZeroI32::new(2).unwrap();

const IN_LOOP: u64 = set_of(&[
    ExtOp::TypeOf,
    ExtOp::NewClosure,
    ExtOp::CloseUpvals,
    ExtOp::NewArray,
    ExtOp::TemplateConcat,
    ExtOp::ForInStart,
    ExtOp::ForInNext,
]);

const fn set_of(ops: &[ExtOp]) -> u64 {
    let (mut set, mut index) = (0, 0);
    while index < ops.len() {
        set |= 1 << ops[index] as u32;
        index += 1;
    }
    set
}

/// Whether `run` knows this instruction. The loop asks for every one behind `Ext`, and a set
/// takes the same code there however many it has.
#[inline(always)]
pub(super) fn runs_in_loop(op: u8) -> bool {
    op < 64 && (IN_LOOP >> op) & 1 != 0
}

/// Runs an instruction without the way through `exec_ext`, which does more than most of these.
/// Returns `None` when it has to go there, and has changed nothing then.
#[inline(never)]
pub(super) fn run(vm: &mut Vm, word: u32, payload: u32) -> Option<NonZeroI32> {
    let op = decode_a(word);
    let base = vm.top_reg_base();
    if op == ExtOp::ForInStart as u8 {
        let dst = decode_bx(word) as u8;
        return iter::for_in_start_fast(vm, base, dst, payload as u8).then_some(STEP_TWO);
    }
    if op == ExtOp::ForInNext as u8 {
        let arg0 = decode_bx(word);
        let val = arg0 as u8;
        let iter_reg = (arg0 >> 8) as u8;
        return iter::for_in_next_fast(vm, base, val, iter_reg, payload);
    }
    if op == ExtOp::NewClosure as u8 || op == ExtOp::CloseUpvals as u8 {
        return upvalue::run_in_loop(vm, word, payload).then_some(STEP_TWO);
    }
    let (first, count) = (payload as u8, (payload >> 8) as u8);
    let result = if op == ExtOp::NewArray as u8 {
        iter::array_from_window(vm, base, first, count)
    } else if op == ExtOp::TemplateConcat as u8 {
        iter::short_template(vm, base, first, count)?
    } else {
        let source = vm.regs.get(base + usize::from(first)).copied();
        ops::typeof_value(vm, source.unwrap_or(Value::UNDEFINED))
    };
    if let Some(slot) = vm.regs.get_mut(base + usize::from(decode_bx(word) as u8)) {
        *slot = result;
    }
    Some(STEP_TWO)
}
