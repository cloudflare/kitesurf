// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instructions with their own number behind `Ext` that short loops run all the time. They stay
//! in the running function, so the interpreter loop can go on without looking anything up.

use super::{Vm, ops, upvalue};
use crate::compiler::bytecode::{ExtOp, decode_a, decode_bx};
use crate::value::Value;

const IN_LOOP: u64 = set_of(&[ExtOp::TypeOf, ExtOp::NewClosure, ExtOp::CloseUpvals]);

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
/// Returns `false` when it has to go there, and has changed nothing then.
#[inline(never)]
pub(super) fn run(vm: &mut Vm, word: u32, payload: u32) -> bool {
    let op = decode_a(word);
    if op != ExtOp::TypeOf as u8 {
        return upvalue::run_in_loop(vm, word, payload);
    }
    let base = vm.top_reg_base();
    let source = vm.regs.get(base + usize::from(payload as u8)).copied();
    let result = ops::typeof_value(vm, source.unwrap_or(Value::UNDEFINED));
    if let Some(slot) = vm.regs.get_mut(base + usize::from(decode_bx(word) as u8)) {
        *slot = result;
    }
    true
}
