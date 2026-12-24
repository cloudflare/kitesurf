// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast VM paths for <=6-limb BigInt arithmetic and comparisons.
//! Skips coercion wrappers and checks operand tags once before the kernel.

use core::cmp::Ordering;

use crate::bigint::{BigInt, Sign};
use crate::builtins::bigint_div::{self, DivFastErr};
use crate::builtins::bigint_ops;
use crate::compiler::bytecode::CompareTest;
use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::value::Value;

use super::{OpResult, Vm, exception};

#[inline]
fn lookup_pair(heap: &Heap, left: Value, right: Value) -> Option<(&BigInt, &BigInt)> {
    Some((
        heap.bigints.get_raw(left.bigint_raw_unchecked())?,
        heap.bigints.get_raw(right.bigint_raw_unchecked())?,
    ))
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
fn alloc_result(vm: &mut Vm, pc: u32, res: Result<BigInt, JsError>) -> OpResult {
    match res {
        Ok(big) => OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(big))),
        Err(err) => exception::raise_error(vm, pc, err),
    }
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
    let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
        return mix_error(vm, pc);
    };
    if a.is_zero() {
        return OpResult::Value(right);
    }
    if b.is_zero() {
        return OpResult::Value(left);
    }
    if !a.is_inline() || !b.is_inline() {
        return add_large(vm, left, right, pc);
    }
    let mut buf = [0u64; 7];
    let Some((sign, len)) = a.try_add_small_into(b, &mut buf) else {
        return add_large(vm, left, right, pc);
    };
    OpResult::Value(Value::from_bigint(
        vm.heap.alloc_bigint_from_slice(sign, &buf[..len]),
    ))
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
    let equal = left.to_bits() == right.to_bits();
    let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
        return mix_error(vm, pc);
    };
    if b.is_zero() {
        return OpResult::Value(left);
    }
    if equal {
        let id = vm.heap.alloc_bigint_u64(Sign::Zero, 0);
        return OpResult::Value(Value::from_bigint(id));
    }
    if !a.is_inline() || !b.is_inline() {
        return sub_large(vm, left, right, pc);
    }
    let mut buf = [0u64; 7];
    let Some((sign, len)) = a.try_sub_small_into(b, &mut buf) else {
        return sub_large(vm, left, right, pc);
    };
    OpResult::Value(Value::from_bigint(
        vm.heap.alloc_bigint_from_slice(sign, &buf[..len]),
    ))
}

#[inline]
pub(super) fn mul(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let same = left.to_bits() == right.to_bits();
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
    if !a.is_inline() || !b.is_inline() {
        return mul_large(vm, left, right, pc);
    }
    let mut buf = [0u64; 12];
    let Some((sign, len)) = a.mul_small_into(b, &mut buf) else {
        return mul_large(vm, left, right, pc);
    };
    let _ = same;
    OpResult::Value(Value::from_bigint(
        vm.heap.alloc_bigint_from_slice(sign, &buf[..len]),
    ))
}

#[inline]
pub(super) fn sub_i32(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let Some(step) = right.as_i32() else {
        return mix_error(vm, pc);
    };
    if step == 0 {
        return OpResult::Value(left);
    }
    let Some(big) = vm.heap.bigints.get_raw(left.bigint_raw_unchecked()) else {
        return mix_error(vm, pc);
    };
    if !big.is_inline() {
        return sub_i32_large(vm, left, step, pc);
    }
    let mut buf = [0u64; 7];
    let Some((sign, len)) = big.try_sub_i32_small_into(step, &mut buf) else {
        return sub_i32_large(vm, left, step, pc);
    };
    OpResult::Value(Value::from_bigint(
        vm.heap.alloc_bigint_from_slice(sign, &buf[..len]),
    ))
}

pub(super) fn neg(vm: &mut Vm, value: Value, pc: u32) -> OpResult {
    let Some(big) = vm.heap.bigints.get_raw(value.bigint_raw_unchecked()) else {
        return mix_error(vm, pc);
    };
    if big.is_zero() {
        return OpResult::Value(value);
    }
    let sign = match big.sign() {
        Sign::Plus => Sign::Minus,
        Sign::Minus => Sign::Plus,
        Sign::Zero => Sign::Zero,
    };
    if big.is_inline() {
        let mut buf = [0u64; 7];
        let len = big.magnitude().with_u64_limbs(|limbs| {
            buf[..limbs.len()].copy_from_slice(limbs);
            limbs.len()
        });
        return OpResult::Value(Value::from_bigint(
            vm.heap.alloc_bigint_from_slice(sign, &buf[..len]),
        ));
    }
    let negated = -big;
    OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(negated)))
}

pub(super) fn div(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    match bigint_div::div_or_rem_into_heap(&mut vm.heap, &mut vm.bigint_scratch, left, right, true)
    {
        Ok(value) => OpResult::Value(value),
        Err(DivFastErr::DivByZero) => div_zero_error(vm, pc),
        Err(DivFastErr::Invalid) => mix_error(vm, pc),
    }
}

pub(super) fn rem(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    match bigint_div::div_or_rem_into_heap(&mut vm.heap, &mut vm.bigint_scratch, left, right, false)
    {
        Ok(value) => OpResult::Value(value),
        Err(DivFastErr::DivByZero) => div_zero_error(vm, pc),
        Err(DivFastErr::Invalid) => mix_error(vm, pc),
    }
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
