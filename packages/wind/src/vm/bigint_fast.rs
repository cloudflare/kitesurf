// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast VM paths for <=4-limb BigInt arithmetic and comparisons.
//! Skips coercion wrappers and checks operand tags once before the kernel.

use core::cmp::Ordering;

use crate::bigint::BigInt;
use crate::builtins::{bigint_div, bigint_ops};
use crate::compiler::bytecode::{CompareTest, Opcode, decode_a, decode_b, decode_op, encode_abci};
use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::host::HostHooks;
use crate::value::Value;

use super::{OpResult, Vm, exception, ops};

#[inline]
fn lookup_pair(heap: &Heap, left: Value, right: Value) -> Option<(&BigInt, &BigInt)> {
    Some((
        heap.bigints.get_raw(left.bigint_raw_unchecked())?,
        heap.bigints.get_raw(right.bigint_raw_unchecked())?,
    ))
}

#[inline]
fn lookup_triple(heap: &Heap, a: Value, b: Value, m: Value) -> Option<(&BigInt, &BigInt, &BigInt)> {
    let (x, y) = lookup_pair(heap, a, b)?;
    Some((x, y, heap.bigints.get_raw(m.bigint_raw_unchecked())?))
}

#[cold]
#[inline(never)]
fn mix_error(vm: &mut Vm, pc: u32) -> OpResult {
    exception::raise_error(
        vm,
        pc,
        JsError::new(
            ErrorKind::TypeError,
            "Cannot mix BigInt and other types, use explicit conversions",
        ),
    )
}

#[cold]
#[inline(never)]
fn div_zero_error(vm: &mut Vm, pc: u32) -> OpResult {
    exception::raise_error(
        vm,
        pc,
        JsError::new(ErrorKind::RangeError, "BigInt division by zero"),
    )
}

#[cold]
#[inline(never)]
fn alloc_result(vm: &mut Vm, pc: u32, res: Result<BigInt, JsError>) -> OpResult {
    match res {
        Ok(big) => OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(big))),
        Err(err) => exception::raise_error(vm, pc, err),
    }
}

#[cold]
#[inline(never)]
fn overflow_error(vm: &mut Vm, pc: u32) -> OpResult {
    exception::raise_error(
        vm,
        pc,
        JsError::new(ErrorKind::RangeError, "Maximum BigInt size exceeded"),
    )
}

#[cold]
#[inline(never)]
fn add_large(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let res = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        bigint_ops::add(a, b)
    };
    alloc_result(vm, pc, res)
}

#[cold]
#[inline(never)]
fn sub_large(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let res = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        bigint_ops::sub(a, b)
    };
    alloc_result(vm, pc, res)
}

#[cold]
#[inline(never)]
fn mul_large(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let res = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        bigint_ops::mul(a, b)
    };
    alloc_result(vm, pc, res)
}

#[cold]
#[inline(never)]
fn sub_i32_large(vm: &mut Vm, left: Value, step: i32, pc: u32) -> OpResult {
    let res = {
        let Some(big) = vm.heap.bigints.get_raw(left.bigint_raw_unchecked()) else {
            return mix_error(vm, pc);
        };
        bigint_ops::sub(big, &BigInt::from(step))
    };
    alloc_result(vm, pc, res)
}

#[inline]
pub(super) fn add(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let small = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        if a.is_zero() {
            return OpResult::Value(right);
        }
        if b.is_zero() {
            return OpResult::Value(left);
        }
        a.try_add_small(b)
    };
    match small {
        Some(big) => OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(big))),
        None => add_large(vm, left, right, pc),
    }
}

pub(super) fn add_checked(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    if Value::both_bigint(left, right) {
        add(vm, left, right, pc)
    } else {
        mix_error(vm, pc)
    }
}

#[inline]
pub(super) fn sub(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let small = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        if b.is_zero() {
            return OpResult::Value(left);
        }
        if left.to_bits() == right.to_bits() {
            Some(BigInt::ZERO)
        } else {
            a.try_sub_small(b)
        }
    };
    match small {
        Some(big) => OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(big))),
        None => sub_large(vm, left, right, pc),
    }
}

#[inline]
pub(super) fn mul(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let small = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        if a.is_zero() {
            return OpResult::Value(left);
        }
        if b.is_zero() {
            return OpResult::Value(right);
        }
        if a.is_one() {
            return OpResult::Value(right);
        }
        if b.is_one() {
            return OpResult::Value(left);
        }
        a.try_mul_small(b)
    };
    match small {
        Some(big) => OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(big))),
        None => mul_large(vm, left, right, pc),
    }
}

#[inline]
pub(super) fn rem(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let res = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        if b.is_zero() {
            return div_zero_error(vm, pc);
        }
        if a.is_zero() {
            return OpResult::Value(left);
        }
        let gc_count = vm.heap.gc_count();
        match bigint_div::try_rem_fast(
            &mut vm.bigint_scratch,
            a,
            b,
            right.bigint_raw_unchecked(),
            gc_count,
        ) {
            Ok(value) => value,
            Err(_) => return overflow_error(vm, pc),
        }
    };
    match res {
        None => OpResult::Value(left),
        Some(big) => OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(big))),
    }
}

#[inline]
pub(super) fn div(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let res = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        if b.is_zero() {
            return div_zero_error(vm, pc);
        }
        if a.is_zero() || b.is_one() {
            return OpResult::Value(left);
        }
        let gc_count = vm.heap.gc_count();
        match bigint_div::try_div_fast(
            &mut vm.bigint_scratch,
            a,
            b,
            right.bigint_raw_unchecked(),
            gc_count,
        ) {
            Ok(value) => value,
            Err(_) => return overflow_error(vm, pc),
        }
    };
    OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(res)))
}

#[inline(never)]
pub(super) fn mul_mod(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: Value,
    b: Value,
    m: Value,
    is_pow2: bool,
    pc: u32,
) -> OpResult {
    if Value::both_bigint(a, b) && m.is_bigint() {
        let res = {
            let Some((x, y, modulus)) = lookup_triple(&vm.heap, a, b, m) else {
                return mix_error(vm, pc);
            };
            if modulus.is_zero() {
                return div_zero_error(vm, pc);
            }
            if x.is_zero() || y.is_zero() {
                return OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(BigInt::ZERO)));
            }
            let gc_count = vm.heap.gc_count();
            bigint_div::try_mul_mod_fast(
                &mut vm.bigint_scratch,
                x,
                y,
                modulus,
                m.bigint_raw_unchecked(),
                gc_count,
                is_pow2 || a.to_bits() == b.to_bits(),
            )
        };
        match res {
            Ok(Some(big)) => return OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(big))),
            Ok(None) => {}
            Err(_) => return overflow_error(vm, pc),
        }
    }
    mul_mod_slow(vm, host, a, b, m, is_pow2, pc)
}

#[inline]
pub(super) fn bitwise(vm: &mut Vm, op: Opcode, left: Value, right: Value, pc: u32) -> OpResult {
    let res = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        match op {
            Opcode::BitAnd => a
                .checked_bitand(b)
                .map_err(|_| bigint_ops::overflow_error()),
            Opcode::BitOr => a.checked_bitor(b).map_err(|_| bigint_ops::overflow_error()),
            Opcode::BitXor => a
                .checked_bitxor(b)
                .map_err(|_| bigint_ops::overflow_error()),
            Opcode::Shl => {
                if a.is_zero() || b.is_zero() {
                    return OpResult::Value(left);
                }
                if b.sign() == crate::bigint::Sign::Plus
                    && let Some(shift) = b.magnitude().to_u64()
                {
                    a.checked_shl(shift)
                        .map_err(|_| bigint_ops::overflow_error())
                } else {
                    bigint_ops::shl(a, b)
                }
            }
            Opcode::Shr => {
                if a.is_zero() || b.is_zero() {
                    return OpResult::Value(left);
                }
                if b.sign() == crate::bigint::Sign::Plus
                    && let Some(shift) = b.magnitude().to_u64()
                {
                    a.checked_shr(shift)
                        .map_err(|_| bigint_ops::overflow_error())
                } else {
                    bigint_ops::shr(a, b)
                }
            }
            _ => Err(JsError::new(
                ErrorKind::TypeError,
                "unsigned shift is not supported for BigInt",
            )),
        }
    };
    match res {
        Ok(big) => OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(big))),
        Err(err) => exception::raise_error(vm, pc, err),
    }
}

#[cold]
#[inline(never)]
fn mul_mod_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: Value,
    b: Value,
    m: Value,
    is_pow2: bool,
    pc: u32,
) -> OpResult {
    let root_base = vm.enter_roots();
    vm.root_temp(a);
    vm.root_temp(b);
    vm.root_temp(m);
    let prod = if is_pow2 {
        let two = Value::from_bigint(vm.heap.alloc_bigint(BigInt::from(2)));
        vm.root_temp(two);
        match ops::pow_slow(vm, host, a, two, pc) {
            OpResult::Value(value) => value,
            result => {
                vm.exit_roots(root_base);
                return result;
            }
        }
    } else {
        match ops::mul_slow(vm, host, a, b, pc) {
            OpResult::Value(value) => value,
            result => {
                vm.exit_roots(root_base);
                return result;
            }
        }
    };
    vm.root_temp(prod);
    let result = ops::mod_slow(vm, host, prod, m, pc);
    vm.exit_roots(root_base);
    result
}

/// Dispatches a slow `UpdateNumeric` step: `++`/`--` allows BigInts, while `x - imm` rejects
/// them. Checks exact instruction boundaries so a payload word cannot spoof postfix `x++`.
#[cold]
#[inline(never)]
pub(crate) fn update_or_sub_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    imm: i32,
    pc: u32,
) -> OpResult {
    let right = Value::from_i32(-imm);
    if is_update_instruction(vm, pc, imm) {
        return ops::numeric_sub_slow(vm, host, source, right, pc);
    }
    ops::sub_slow(vm, host, source, right, pc)
}

fn is_update_instruction(vm: &Vm, pc: u32, imm: i32) -> bool {
    if !(-1..=1).contains(&imm) {
        return false;
    }
    if imm == 0 {
        return true;
    }
    let Some(frame) = vm.frames.last() else {
        return true;
    };
    let Some(body) = vm
        .chunks
        .get(frame.chunk())
        .and_then(|chunk| chunk.as_resident())
    else {
        return true;
    };
    let code = &body.code;
    let Some(&word) = code.get(pc as usize) else {
        return true;
    };
    let (a, b) = (decode_a(word), decode_b(word));
    if decode_op(word) == Opcode::StepLtJmp || a == b {
        return true;
    }
    let want = encode_abci(Opcode::UpdateNumeric, b, a, 0);
    let target = pc as usize;
    let mut cursor = 0usize;
    while cursor < target {
        let width = crate::compiler::bytecode::decode::instruction_words(code[cursor]);
        if cursor + width == target {
            return code[cursor] == want;
        }
        cursor += width;
    }
    false
}

#[inline]
pub(super) fn sub_i32(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let Some(step) = right.as_i32() else {
        return mix_error(vm, pc);
    };
    if step == 0 {
        return OpResult::Value(left);
    }
    let small = {
        let Some(big) = vm.heap.bigints.get_raw(left.bigint_raw_unchecked()) else {
            return mix_error(vm, pc);
        };
        big.try_sub_i32_small(step)
    };
    match small {
        Some(res) => OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(res))),
        None => sub_i32_large(vm, left, step, pc),
    }
}

#[inline]
pub(super) fn eq_bigints(heap: &Heap, left: Value, right: Value) -> bool {
    if left.to_bits() == right.to_bits() {
        return true;
    }
    match (
        heap.bigints.get_raw(left.bigint_raw_unchecked()),
        heap.bigints.get_raw(right.bigint_raw_unchecked()),
    ) {
        (Some(a), Some(b)) => a.eq_fast(b),
        (None, None) => true,
        _ => false,
    }
}

#[inline]
pub(super) fn cmp_fast(heap: &Heap, left: Value, right: Value) -> Option<Ordering> {
    if Value::both_bigint(left, right) {
        if left.to_bits() == right.to_bits() {
            return Some(Ordering::Equal);
        }
        let (a, b) = lookup_pair(heap, left, right)?;
        return Some(a.cmp_fast(b));
    }
    if left.is_bigint() && right.is_i32() {
        let a = heap.bigints.get_raw(left.bigint_raw_unchecked())?;
        return Some(a.cmp_i32(right.as_i32_unchecked()));
    }
    if left.is_i32() && right.is_bigint() {
        let b = heap.bigints.get_raw(right.bigint_raw_unchecked())?;
        return Some(b.cmp_i32(left.as_i32_unchecked()).reverse());
    }
    None
}

#[inline]
pub(super) fn compare_jump(
    heap: &Heap,
    test: CompareTest,
    left: Value,
    right: Value,
) -> Option<bool> {
    if matches!(test, CompareTest::StrictEq) {
        if Value::both_bigint(left, right) {
            return Some(eq_bigints(heap, left, right));
        }
        if (left.is_bigint() && right.is_i32()) || (left.is_i32() && right.is_bigint()) {
            return Some(false);
        }
        return None;
    }
    if !matches!(
        test,
        CompareTest::Lt
            | CompareTest::Le
            | CompareTest::Gt
            | CompareTest::Ge
            | CompareTest::LooseEq
    ) {
        return None;
    }
    let order = cmp_fast(heap, left, right)?;
    Some(match test {
        CompareTest::Lt => order == Ordering::Less,
        CompareTest::Le => order != Ordering::Greater,
        CompareTest::Gt => order == Ordering::Greater,
        CompareTest::Ge => order != Ordering::Less,
        CompareTest::LooseEq => order == Ordering::Equal,
        _ => return None,
    })
}

#[cfg(test)]
#[path = "bigint_fast_tests.rs"]
mod bigint_fast_tests;
