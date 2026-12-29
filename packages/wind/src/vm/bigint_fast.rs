// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast VM paths for <=4-limb BigInt arithmetic and comparisons.
//! Skips coercion wrappers and checks operand tags once before the kernel.

use core::cmp::Ordering;
use alloc::vec::Vec;

use crate::bigint::{
    BigInt, Sign, add_limbs_into, bitwise_limbs_into, mul_by_u64_into, mul_schoolbook_into,
    shl_limbs_into, shr_limbs_into, sqr_schoolbook_into, sub_limbs_into,
};
use crate::builtins::bigint_div::{self, DivOutcome};
use crate::builtins::bigint_ops;
use crate::compiler::bytecode::{CompareTest, Opcode, decode_a, decode_b, decode_op, encode_abci};
use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::host::HostHooks;
use crate::value::Value;

use super::{OpResult, Vm, exception, ops};

const MAX_SCRATCH_LIMBS: usize = 128;

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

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

fn negate_sign(sign: Sign) -> Sign {
    match sign {
        Sign::Plus => Sign::Minus,
        Sign::Minus => Sign::Plus,
        Sign::Zero => Sign::Zero,
    }
}

fn with_limbs_pair<R>(a: &BigInt, b: &BigInt, f: impl FnOnce(&[u64], &[u64]) -> R) -> R {
    a.magnitude()
        .with_u64_limbs(|x| b.magnitude().with_u64_limbs(|y| f(x, y)))
}

fn copy_limbs_into(src: &[u64], out: &mut Vec<u64>) -> usize {
    if out.len() < src.len() {
        out.resize(src.len(), 0);
    }
    out[..src.len()].copy_from_slice(src);
    src.len()
}

fn combine_mag_into(a: &BigInt, b: &BigInt, b_sign: Sign, out: &mut Vec<u64>) -> (Sign, usize) {
    let a_sign = a.sign();
    if a_sign == Sign::Zero {
        let len = b.magnitude().with_u64_limbs(|y| copy_limbs_into(y, out));
        return (b_sign, len);
    }
    if b_sign == Sign::Zero {
        let len = a.magnitude().with_u64_limbs(|x| copy_limbs_into(x, out));
        return (a_sign, len);
    }
    if a_sign == b_sign {
        let len = with_limbs_pair(a, b, |x, y| add_limbs_into(x, y, out));
        return (a_sign, len);
    }
    match a.magnitude().cmp(b.magnitude()) {
        Ordering::Equal => (Sign::Zero, 0),
        Ordering::Greater => {
            let len = with_limbs_pair(a, b, |x, y| sub_limbs_into(x, y, out));
            (a_sign, len)
        }
        Ordering::Less => {
            let len = with_limbs_pair(a, b, |x, y| sub_limbs_into(y, x, out));
            (b_sign, len)
        }
    }
}

fn mul_mag_into(a: &BigInt, b: &BigInt, out: &mut Vec<u64>) -> (Sign, usize) {
    let sign = if a.sign() == b.sign() {
        Sign::Plus
    } else {
        Sign::Minus
    };
    if a.limb_len() == 1 || b.limb_len() == 1 {
        let (limbs_big, scalar_big) = if a.limb_len() == 1 { (b, a) } else { (a, b) };
        let scalar = scalar_big.magnitude().low_u64();
        let len = limbs_big
            .magnitude()
            .with_u64_limbs(|limbs| mul_by_u64_into(limbs, scalar, out));
        return (sign, len);
    }
    if core::ptr::eq(a, b) {
        let len = a.magnitude().with_u64_limbs(|limbs| {
            let need = limbs.len() * 2;
            if out.len() < need {
                out.resize(need, 0);
            }
            sqr_schoolbook_into(limbs, &mut out[..need])
        });
        return (sign, len);
    }
    let len = with_limbs_pair(a, b, |x, y| {
        let need = x.len() + y.len();
        if out.len() < need {
            out.resize(need, 0);
        }
        let (outer, inner) = if x.len() <= y.len() { (x, y) } else { (y, x) };
        mul_schoolbook_into(outer, inner, &mut out[..need])
    });
    (sign, len)
}

fn finish_product_outcome(vm: &mut Vm, sign: Sign, len: usize) -> OpResult {
    let id = {
        let product = vm.bigint_scratch.product_buf_mut();
        vm.heap.alloc_bigint_limbs(sign, &product[..len])
    };
    vm.bigint_scratch.release_large_buffers();
    OpResult::Value(Value::from_bigint(id))
}

#[cold]
#[inline(never)]
fn add_large(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let plan = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        if a.limb_len() <= MAX_SCRATCH_LIMBS && b.limb_len() <= MAX_SCRATCH_LIMBS {
            let product = vm.bigint_scratch.product_buf_mut();
            Some(combine_mag_into(a, b, b.sign(), product))
        } else {
            None
        }
    };
    if let Some((sign, len)) = plan {
        return finish_product_outcome(vm, sign, len);
    }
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
    let plan = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        if a.limb_len() <= MAX_SCRATCH_LIMBS && b.limb_len() <= MAX_SCRATCH_LIMBS {
            let product = vm.bigint_scratch.product_buf_mut();
            Some(combine_mag_into(a, b, negate_sign(b.sign()), product))
        } else {
            None
        }
    };
    if let Some((sign, len)) = plan {
        return finish_product_outcome(vm, sign, len);
    }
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
    let plan = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        if a.limb_len() + b.limb_len() <= MAX_SCRATCH_LIMBS {
            let product = vm.bigint_scratch.product_buf_mut();
            Some(mul_mag_into(a, b, product))
        } else {
            None
        }
    };
    if let Some((sign, len)) = plan {
        return finish_product_outcome(vm, sign, len);
    }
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
    let mut buf = [0u64; 7];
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
        a.try_add_small_into(b, &mut buf)
    };
    match small {
        Some((sign, len)) => {
            let id = vm.heap.alloc_bigint_limbs(sign, &buf[..len]);
            OpResult::Value(Value::from_bigint(id))
        }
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
    let mut buf = [0u64; 7];
    let small = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        if b.is_zero() {
            return OpResult::Value(left);
        }
        if left.to_bits() == right.to_bits() {
            Some((Sign::Zero, 0))
        } else {
            a.try_sub_small_into(b, &mut buf)
        }
    };
    match small {
        Some((sign, len)) => {
            let id = vm.heap.alloc_bigint_limbs(sign, &buf[..len]);
            OpResult::Value(Value::from_bigint(id))
        }
        None => sub_large(vm, left, right, pc),
    }
}

#[inline]
pub(super) fn mul(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let mut buf = [0u64; 12];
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
        a.try_mul_small_into(b, &mut buf)
    };
    match small {
        Some((sign, len)) => {
            let id = vm.heap.alloc_bigint_limbs(sign, &buf[..len]);
            OpResult::Value(Value::from_bigint(id))
        }
        None => mul_large(vm, left, right, pc),
    }
}

fn finish_div_outcome(vm: &mut Vm, left: Value, outcome: DivOutcome) -> OpResult {
    let id = match outcome {
        DivOutcome::Left => return OpResult::Value(left),
        DivOutcome::Zero => vm.heap.alloc_bigint_u64(Sign::Zero, 0),
        DivOutcome::Word(sign, word) => vm.heap.alloc_bigint_u64(sign, word),
        DivOutcome::Small(sign, len) => {
            let len = len as usize;
            let slice = &vm.bigint_scratch.small_out[..len];
            vm.heap.alloc_bigint_limbs(sign, slice)
        }
        DivOutcome::Dividend(sign, len) => {
            let slice = vm.bigint_scratch.dividend_slice(len);
            let id = vm.heap.alloc_bigint_limbs(sign, slice);
            vm.bigint_scratch.release_large_buffers();
            id
        }
        DivOutcome::Quotient(sign, len) => {
            let slice = vm.bigint_scratch.quotient_slice(len);
            let id = vm.heap.alloc_bigint_limbs(sign, slice);
            vm.bigint_scratch.release_large_buffers();
            id
        }
        DivOutcome::Product(sign, len) => {
            let slice = vm.bigint_scratch.product_slice(len);
            let id = vm.heap.alloc_bigint_limbs(sign, slice);
            vm.bigint_scratch.release_large_buffers();
            id
        }
        DivOutcome::NegLeft => {
            let Some(id) = left.as_bigint() else {
                return OpResult::Value(left);
            };
            let Some(new_id) = vm.heap.alloc_bigint_negated(id) else {
                return OpResult::Value(left);
            };
            new_id
        }
        DivOutcome::Big(value) => vm.heap.alloc_bigint(value),
    };
    OpResult::Value(Value::from_bigint(id))
}

#[inline]
pub(super) fn rem(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let outcome = {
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
        match bigint_div::try_rem_fast_into(
            &mut vm.bigint_scratch,
            a,
            b,
            right.bigint_raw_unchecked(),
            gc_count,
        ) {
            Ok(outcome) => outcome,
            Err(_) => return overflow_error(vm, pc),
        }
    };
    finish_div_outcome(vm, left, outcome)
}

#[inline]
pub(super) fn div(vm: &mut Vm, left: Value, right: Value, pc: u32) -> OpResult {
    let outcome = {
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
        match bigint_div::try_div_fast_into(
            &mut vm.bigint_scratch,
            a,
            b,
            right.bigint_raw_unchecked(),
            gc_count,
        ) {
            Ok(outcome) => outcome,
            Err(_) => return overflow_error(vm, pc),
        }
    };
    finish_div_outcome(vm, left, outcome)
}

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
        let mut zero = false;
        let res = {
            let Some((x, y, modulus)) = lookup_triple(&vm.heap, a, b, m) else {
                return mix_error(vm, pc);
            };
            if modulus.is_zero() {
                return div_zero_error(vm, pc);
            }
            if x.is_zero() || y.is_zero() {
                zero = true;
                Ok(None)
            } else {
                let gc_count = vm.heap.gc_count();
                bigint_div::try_mul_mod_fast_into(
                    &mut vm.bigint_scratch,
                    x,
                    y,
                    modulus,
                    m.bigint_raw_unchecked(),
                    gc_count,
                    is_pow2 || a.to_bits() == b.to_bits(),
                )
            }
        };
        if zero {
            return finish_div_outcome(vm, a, DivOutcome::Zero);
        }
        match res {
            Ok(Some(outcome)) => return finish_div_outcome(vm, a, outcome),
            Ok(None) => {}
            Err(_) => return overflow_error(vm, pc),
        }
    }
    mul_mod_slow(vm, host, a, b, m, is_pow2, pc)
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
    let mut buf = [0u64; 7];
    let small = {
        let Some(big) = vm.heap.bigints.get_raw(left.bigint_raw_unchecked()) else {
            return mix_error(vm, pc);
        };
        big.try_sub_i32_small_into(step, &mut buf)
    };
    match small {
        Some((sign, len)) => {
            let id = vm.heap.alloc_bigint_limbs(sign, &buf[..len]);
            OpResult::Value(Value::from_bigint(id))
        }
        None => sub_i32_large(vm, left, step, pc),
    }
}

pub(super) fn neg(vm: &mut Vm, value: Value, pc: u32) -> OpResult {
    let Some(id) = value.as_bigint() else {
        return exception::raise_error(vm, pc, type_error("invalid BigInt operand"));
    };
    match vm.heap.alloc_bigint_negated(id) {
        Some(new_id) => OpResult::Value(Value::from_bigint(new_id)),
        None => exception::raise_error(vm, pc, type_error("invalid BigInt operand")),
    }
}

enum ShiftPlan {
    Left(Value),
    Word(Sign, u64),
    Limbs(Sign, usize),
    Fallback,
}

enum LogicPlan {
    Word(Sign, u64),
    Limbs(Sign, usize),
    Fallback,
}

fn bitand_word(a: &BigInt, b: &BigInt) -> Option<(Sign, u64)> {
    if a.sign() == Sign::Minus || b.sign() == Sign::Minus {
        return None;
    }
    if let Some(mask) = b.magnitude().to_u64() {
        return Some((Sign::Plus, a.magnitude().low_u64() & mask));
    }
    let mask = a.magnitude().to_u64()?;
    Some((Sign::Plus, mask & b.magnitude().low_u64()))
}

fn shift_fallback(vm: &mut Vm, op: Opcode, left: Value, right: Value, pc: u32) -> OpResult {
    let result = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        match op {
            Opcode::Shl => bigint_ops::shl(a, b),
            Opcode::Shr => bigint_ops::shr(a, b),
            _ => Err(type_error("unsigned shift is not supported for BigInt")),
        }
    };
    alloc_result(vm, pc, result)
}

fn shift_fast(vm: &mut Vm, op: Opcode, left: Value, right: Value, pc: u32) -> OpResult {
    let plan = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        if a.is_zero() || b.is_zero() {
            ShiftPlan::Left(left)
        } else {
            let left_shift = (b.sign() != Sign::Minus) != (op == Opcode::Shr);
            let shift = b.magnitude().to_u64();
            if left_shift {
                let fits = shift.is_some_and(|shift| {
                    usize::try_from(shift / 64).ok().is_some_and(|word_shift| {
                        a.limb_len()
                            .checked_add(word_shift)
                            .and_then(|v| v.checked_add(1))
                            .is_some_and(|need| need <= MAX_SCRATCH_LIMBS)
                    })
                });
                if fits {
                    let shift = shift.unwrap_or(0);
                    let len = {
                        let product = vm.bigint_scratch.product_buf_mut();
                        a.magnitude()
                            .with_u64_limbs(|limbs| shl_limbs_into(limbs, shift, product))
                    };
                    ShiftPlan::Limbs(a.sign(), len)
                } else {
                    ShiftPlan::Fallback
                }
            } else {
                let (sign, word) = if a.sign() == Sign::Minus {
                    (Sign::Minus, 1)
                } else {
                    (Sign::Plus, 0)
                };
                match shift {
                    None => ShiftPlan::Word(sign, word),
                    Some(shift) if shift >= a.bits() => ShiftPlan::Word(sign, word),
                    Some(shift) if a.limb_len() <= MAX_SCRATCH_LIMBS => {
                        let len = {
                            let product = vm.bigint_scratch.product_buf_mut();
                            a.magnitude().with_u64_limbs(|limbs| {
                                shr_limbs_into(limbs, shift, a.sign() == Sign::Minus, product)
                            })
                        };
                        ShiftPlan::Limbs(a.sign(), len)
                    }
                    Some(_) => ShiftPlan::Fallback,
                }
            }
        }
    };
    match plan {
        ShiftPlan::Left(value) => OpResult::Value(value),
        ShiftPlan::Word(sign, word) => {
            let id = vm.heap.alloc_bigint_u64(sign, word);
            OpResult::Value(Value::from_bigint(id))
        }
        ShiftPlan::Limbs(sign, len) => finish_product_outcome(vm, sign, len),
        ShiftPlan::Fallback => shift_fallback(vm, op, left, right, pc),
    }
}

fn bitwise_fallback(vm: &mut Vm, op: Opcode, left: Value, right: Value, pc: u32) -> OpResult {
    let result = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        match op {
            Opcode::BitAnd => bigint_ops::checked_and(a, b),
            Opcode::BitOr => bigint_ops::checked_or(a, b),
            Opcode::BitXor => bigint_ops::checked_xor(a, b),
            _ => Err(type_error("unsigned shift is not supported for BigInt")),
        }
    };
    alloc_result(vm, pc, result)
}

fn bitwise_logic(vm: &mut Vm, op: Opcode, left: Value, right: Value, pc: u32) -> OpResult {
    let plan = {
        let Some((a, b)) = lookup_pair(&vm.heap, left, right) else {
            return mix_error(vm, pc);
        };
        let word = if op == Opcode::BitAnd {
            bitand_word(a, b)
        } else {
            None
        };
        if let Some((sign, word)) = word {
            LogicPlan::Word(sign, word)
        } else {
            let len = a.limb_len().max(b.limb_len()) + 1;
            if len > MAX_SCRATCH_LIMBS {
                LogicPlan::Fallback
            } else {
                let product = vm.bigint_scratch.product_buf_mut();
                if product.len() < len {
                    product.resize(len, 0);
                }
                let (sign, written) = match op {
                    Opcode::BitAnd => bitwise_limbs_into(a, b, |x, y| x & y, &mut product[..len]),
                    Opcode::BitOr => bitwise_limbs_into(a, b, |x, y| x | y, &mut product[..len]),
                    Opcode::BitXor => bitwise_limbs_into(a, b, |x, y| x ^ y, &mut product[..len]),
                    _ => unreachable!(),
                };
                LogicPlan::Limbs(sign, written)
            }
        }
    };
    match plan {
        LogicPlan::Word(sign, word) => {
            let id = vm.heap.alloc_bigint_u64(sign, word);
            OpResult::Value(Value::from_bigint(id))
        }
        LogicPlan::Limbs(sign, len) => finish_product_outcome(vm, sign, len),
        LogicPlan::Fallback => bitwise_fallback(vm, op, left, right, pc),
    }
}

pub(super) fn bitwise(vm: &mut Vm, op: Opcode, left: Value, right: Value, pc: u32) -> OpResult {
    if !Value::both_bigint(left, right) {
        return mix_error(vm, pc);
    }
    match op {
        Opcode::Shl | Opcode::Shr => shift_fast(vm, op, left, right, pc),
        Opcode::BitAnd | Opcode::BitOr | Opcode::BitXor => bitwise_logic(vm, op, left, right, pc),
        _ => exception::raise_error(
            vm,
            pc,
            type_error("unsigned shift is not supported for BigInt"),
        ),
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
