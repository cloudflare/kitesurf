// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Comparisons that only decide where to continue. Most conditions test a value against a
//! constant, so loading it, comparing and jumping would be three instructions for one test.

use super::dispatch_cold::{CompareVerdict, Pin, compare_fast, strict_eq_fast};
use super::{OpResult, Vm, exception, ops};
use crate::builtins::number_ops::to_int32;
use crate::compiler::bytecode::{CompareTest, Opcode, PRIM_NULLISH};
use crate::host::HostHooks;
use crate::value::Value;

impl Pin {
    /// Reads the second word of the instruction at `ipc`.
    #[inline(always)]
    pub(super) fn second_word(&self, ipc: u32) -> u32 {
        self.word_at(ipc + 1)
    }

    /// Reads a word of the instruction that runs.
    /// Nothing else is known to lie inside of the code.
    #[inline(always)]
    pub(super) fn word_at(&self, at: u32) -> u32 {
        // SAFETY: verify_chunk bounds both words of every instruction that has two, and the
        // active frame pins the code of its chunk.
        unsafe { *self.code.add(at as usize) }
    }
}

/// Whether `value` is the constant of a `CmpPrimJmp`. Each of them has only one bit pattern.
#[inline(always)]
pub(super) fn is_prim(value: Value, prim: u16) -> bool {
    match prim {
        PRIM_NULLISH => value.is_nullish(),
        0 => value.is_undefined(),
        1 => value.is_null(),
        2 => value.to_bits() == Value::FALSE.to_bits(),
        _ => value.to_bits() == Value::TRUE.to_bits(),
    }
}

/// Compares two values, or returns `None` when that may run code of the page.
#[inline(always)]
pub(super) fn compare_values(
    vm: &Vm,
    test: CompareTest,
    left: Value,
    right: Value,
) -> Option<bool> {
    match test {
        CompareTest::StrictEq => {
            let known = strict_eq_fast(left, right);
            Some(known.unwrap_or_else(|| ops::strict_eq_value(vm, left, right)))
        }
        CompareTest::LooseEq => super::fast_ops::loose_eq_fast(vm, left, right),
        CompareTest::Lt => compare_fast(Opcode::Lt, left, right),
        CompareTest::Le => compare_fast(Opcode::Le, left, right),
        CompareTest::Gt => compare_fast(Opcode::Lt, right, left),
        CompareTest::Ge => compare_fast(Opcode::Le, right, left),
        CompareTest::Below
        | CompareTest::BelowOrEqual
        | CompareTest::Above
        | CompareTest::AboveOrEqual => compare_unsigned(test, left, right),
    }
}

/// As four more cases in `compare_values`, these doubled the size of the `CmpJmp` arm. All
/// arguments and the result of this call fit in machine registers.
#[inline(never)]
fn compare_unsigned(test: CompareTest, left: Value, right: Value) -> Option<bool> {
    let (left, right) = if Value::both_i32(left, right) {
        (left.as_i32_unchecked(), right.as_i32_unchecked())
    } else {
        (to_int32(left.as_f64()?), to_int32(right.as_f64()?))
    };
    let (left, right) = (left as u32, right as u32);
    Some(match test {
        CompareTest::Below => left < right,
        CompareTest::BelowOrEqual => left <= right,
        CompareTest::Above => left > right,
        CompareTest::AboveOrEqual => left >= right,
        _ => return None,
    })
}

/// Converts both operands with `>>> 0`, the left one first, and compares the results.
/// Only operands that are not numbers get here.
fn unsigned_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    test: CompareTest,
    operands: [Value; 2],
    pc: u32,
) -> OpResult {
    let mut numbers = operands;
    for number in &mut numbers {
        match ops::bitwise_slow(vm, host, Opcode::Ushr, *number, Value::from_i32(0), pc) {
            OpResult::Value(value) => *number = value,
            other => return other,
        }
    }
    let result = compare_unsigned(test, numbers[0], numbers[1]) == Some(true);
    OpResult::Value(super::dispatch::bool_value(result))
}

#[cold]
#[inline(never)]
pub(super) fn compare_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    test: CompareTest,
    left: Value,
    right: Value,
    pc: u32,
) -> CompareVerdict {
    let result = match test {
        CompareTest::StrictEq => OpResult::Value(super::dispatch::bool_value(
            ops::strict_eq_value(vm, left, right),
        )),
        CompareTest::LooseEq => match ops::loose_eq(vm, host, left, right) {
            Ok(equal) => OpResult::Value(super::dispatch::bool_value(equal)),
            Err(error) => exception::raise_error(vm, pc, error),
        },
        CompareTest::Lt => ops::lt_slow(vm, host, left, right, pc),
        CompareTest::Le => ops::le_slow(vm, host, left, right, pc),
        CompareTest::Gt => ops::gt_slow(vm, host, left, right, pc),
        CompareTest::Ge => ops::ge_slow(vm, host, left, right, pc),
        CompareTest::Below
        | CompareTest::BelowOrEqual
        | CompareTest::Above
        | CompareTest::AboveOrEqual => {
            let roots = vm.enter_roots();
            vm.root_temp(right);
            let result = unsigned_slow(vm, host, test, [left, right], pc);
            vm.exit_roots(roots);
            result
        }
    };
    match result {
        OpResult::Value(value) => CompareVerdict::Bool(ops::to_boolean(vm, value)),
        OpResult::Caught => CompareVerdict::Caught,
        OpResult::Unhandled => CompareVerdict::Unhandled,
    }
}

macro_rules! fused_cmp_arm {
    ($vm:expr, $host:expr, $pin:expr, $cmp:expr, $word:expr, $ipc:expr, $pc:expr, $chunk:expr,
     $base:expr, $back_edges:expr, $threshold:expr) => {{
        let left = $pin.reg($base + usize::from(decode_a($word)));
        let right = $pin.reg($base + usize::from(decode_b($word)));
        match compare_verdict($vm, $host, $cmp, left, right, $ipc) {
            CompareVerdict::Bool(result) => {
                $pin.reload_regs($vm);
                $pin.reload_cells($vm);
                if !result {
                    let imm = i32::from(decode_imm8($word));
                    jump_delta!(
                        $vm,
                        $host,
                        $pin,
                        $ipc,
                        imm,
                        $pc,
                        $chunk,
                        $base,
                        $back_edges,
                        $threshold
                    );
                }
            }
            CompareVerdict::Caught => reload_top!($vm, $pin, $pc, $chunk, $base),
            CompareVerdict::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    }};
}

macro_rules! imm_cmp_arm {
    ($cmp:expr, $vm:expr, $host:expr, $pin:expr, $word:expr, $ipc:expr, $pc:expr, $chunk:expr,
     $base:expr, $back_edges:expr, $threshold:expr) => {{
        let left = $pin.reg($base + usize::from(decode_a($word)));
        let imm = i32::from(decode_bx($word));
        let delta = super::sign_extend_24($pin.second_word($ipc)) as i32;
        $pc = $ipc + 2;
        match compare_verdict($vm, $host, $cmp, left, Value::from_i32(imm), $ipc) {
            CompareVerdict::Bool(result) => {
                $pin.reload_regs($vm);
                $pin.reload_cells($vm);
                if !result {
                    jump_delta!(
                        $vm,
                        $host,
                        $pin,
                        $ipc,
                        delta,
                        $pc,
                        $chunk,
                        $base,
                        $back_edges,
                        $threshold
                    );
                }
            }
            CompareVerdict::Caught => reload_top!($vm, $pin, $pc, $chunk, $base),
            CompareVerdict::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    }};
}

macro_rules! test_jump_arm {
    ($vm:expr, $host:expr, $pin:expr, $right:expr, $word:expr, $ipc:expr, $pc:expr, $chunk:expr,
     $base:expr, $back_edges:expr, $threshold:expr) => {{
        let left = $pin.reg($base + usize::from(decode_a($word)));
        let payload = $pin.second_word($ipc);
        let test = CompareTest::from_payload(payload).unwrap_or(CompareTest::StrictEq);
        $pc = $ipc + 2;
        let result = match compare_values($vm, test, left, $right) {
            Some(result) => result,
            None => match compare_slow($vm, $host, test, left, $right, $ipc) {
                CompareVerdict::Bool(result) => {
                    $pin.reload_regs($vm);
                    $pin.reload_cells($vm);
                    result
                }
                CompareVerdict::Caught => {
                    reload_top!($vm, $pin, $pc, $chunk, $base);
                    continue;
                }
                CompareVerdict::Unhandled => return RunStep::Return(Value::UNDEFINED),
            },
        };
        if result == (payload & JUMP_WHEN_TRUE != 0) {
            let delta = super::sign_extend_24(payload) as i32;
            jump_delta!(
                $vm,
                $host,
                $pin,
                $ipc,
                delta,
                $pc,
                $chunk,
                $base,
                $back_edges,
                $threshold
            );
        }
    }};
}
