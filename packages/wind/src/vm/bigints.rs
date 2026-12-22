// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Operators on two BigInts. They need no conversion, so the slow path of each operator asks
//! here first.

use super::{OpResult, Vm};
use crate::builtins::bigint_words::{self as words, Kernel};
use crate::compiler::bytecode::Opcode;
use crate::value::Value;

/// `None` leaves everything to the general code: other operands, numbers of more than some 1,200
/// bits, and everything that throws.
#[inline]
pub(super) fn binary(vm: &mut Vm, op: Opcode, left: Value, right: Value) -> Option<OpResult> {
    if !left.is_bigint() || !right.is_bigint() {
        return None;
    }
    let kernel: Kernel = match op {
        Opcode::Add => words::add,
        Opcode::Sub => words::sub,
        Opcode::Mul => words::mul,
        Opcode::Div => words::div,
        Opcode::Mod => words::rem,
        Opcode::BitAnd => words::and,
        Opcode::BitOr => words::or,
        Opcode::BitXor => words::xor,
        Opcode::Shl => words::shl,
        Opcode::Shr => words::shr,
        _ => return None,
    };
    let merged = vm
        .heap
        .merge_bigints(left.as_bigint()?, right.as_bigint()?, kernel)?;
    Some(OpResult::Value(Value::from_bigint(merged)))
}
