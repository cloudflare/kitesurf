// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! BigInt division and remainder on 64-bit limbs with reusable scratch buffers and divisor
//! caching.

use arrayvec::ArrayVec;
use core::cmp::Ordering;

use super::bigint_mod;
use crate::bigint::{BigInt, BigUint, Sign, mul_wide};
use crate::heap::Heap;
use crate::value::Value;

const MAX_CACHED_LIMBS: usize = 2048;
const MAX_DIVISOR_LIMBS: usize = 64;

/// Scratch buffers and cached normalized divisors kept between calls so each division allocates
/// only its result and avoids repeating normalization for the same modulus.
#[derive(Clone, Default)]
pub(crate) struct DivisionScratch {
    dividend: Vec<u64>,
    divisor: Vec<u64>,
    divisor_raw: Vec<u64>,
    quotient: Vec<u64>,
    divisor_shift: u32,
    divisor_reciprocal: u64,
    u64_divisor: u64,
    u64_reciprocal: u64,
}

impl DivisionScratch {
    fn release_large_buffers(&mut self) {
        for buffer in [&mut self.dividend, &mut self.quotient] {
            if buffer.capacity() > MAX_CACHED_LIMBS {
                *buffer = Vec::new();
            }
        }
    }

    fn u64_reciprocal_for(&mut self, d_norm: u64) -> u64 {
        if self.u64_divisor == d_norm {
            return self.u64_reciprocal;
        }
        let reciprocal = reciprocal_u64(d_norm);
        self.u64_divisor = d_norm;
        self.u64_reciprocal = reciprocal;
        reciprocal
    }
}

pub(crate) enum DivFastErr {
    Invalid,
    DivByZero,
}

enum DivRemAction {
    KeepLeft,
    Zero,
    Word(Sign, u64),
    ScratchQuotient(Sign, usize),
    ScratchDividend(Sign, usize),
    NegLeft,
    TryPseudoMersenne,
    FallbackLarge,
}

pub(crate) fn rem(scratch: &mut DivisionScratch, x: &BigInt, y: &BigInt) -> BigInt {
    div_or_rem(scratch, x, y, false)
}

pub(crate) fn div(scratch: &mut DivisionScratch, x: &BigInt, y: &BigInt) -> BigInt {
    div_or_rem(scratch, x, y, true)
}

fn div_or_rem(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    want_quotient: bool,
) -> BigInt {
    if let Some(d) = y.magnitude().to_u64() {
        if d == 0 {
            return if want_quotient { x / y } else { x % y };
        }
        if let Some(a) = x.magnitude().to_u64() {
            if a < d {
                return if want_quotient {
                    BigInt::ZERO
                } else {
                    x.clone()
                };
            }
            return if want_quotient {
                from_u64_word(quotient_sign(x, y), a / d)
            } else {
                from_u64_word(x.sign(), a % d)
            };
        }
        let x_slice = x.magnitude().as_limbs();
        let result = if want_quotient {
            let q = div_by_u64_limbs(scratch, x_slice, d);
            BigInt::from_u64_slice(quotient_sign(x, y), q)
        } else {
            from_u64_word(x.sign(), rem_by_u64_limbs(scratch, x_slice, d))
        };
        scratch.release_large_buffers();
        return result;
    }
    let y_slice = y.magnitude().as_limbs();
    let divisor_len = y_slice.len();
    if x.magnitude() < y.magnitude() {
        return if want_quotient {
            BigInt::ZERO
        } else {
            x.clone()
        };
    }
    if divisor_len > MAX_DIVISOR_LIMBS {
        return if want_quotient { x / y } else { x % y };
    }
    if !want_quotient && (2..=bigint_mod::MAX_MODULUS_LIMBS).contains(&divisor_len) {
        let top = y_slice[divisor_len - 1];
        if top & top.wrapping_add(1) == 0
            && let Some(rem) = bigint_mod::rem(x, y)
        {
            return rem;
        }
    }
    let x_slice = x.magnitude().as_limbs();
    let result = if want_quotient {
        let q = div_long_limbs(scratch, x_slice, y_slice);
        BigInt::from_u64_slice(quotient_sign(x, y), q)
    } else {
        let r = rem_long_limbs(scratch, x_slice, y_slice);
        BigInt::from_u64_slice(x.sign(), r)
    };
    scratch.release_large_buffers();
    result
}

fn lookup_bigints(heap: &Heap, left: Value, right: Value) -> Option<(&BigInt, &BigInt)> {
    Some((
        heap.bigints.get_raw(left.bigint_raw_unchecked())?,
        heap.bigints.get_raw(right.bigint_raw_unchecked())?,
    ))
}

fn compute_action(
    x: &BigInt,
    y: &BigInt,
    want_quotient: bool,
    scratch: &mut DivisionScratch,
) -> DivRemAction {
    let x_sign = x.sign();
    let q_sign = quotient_sign(x, y);
    if let Some(d) = y.magnitude().to_u64() {
        if d == 1 {
            return if !want_quotient {
                DivRemAction::Zero
            } else if y.sign() == Sign::Plus {
                DivRemAction::KeepLeft
            } else {
                DivRemAction::NegLeft
            };
        }
        if let Some(a) = x.magnitude().to_u64() {
            if a < d {
                return if want_quotient {
                    DivRemAction::Zero
                } else {
                    DivRemAction::KeepLeft
                };
            }
            return if want_quotient {
                DivRemAction::Word(q_sign, a / d)
            } else {
                DivRemAction::Word(x_sign, a % d)
            };
        }
        if !want_quotient && d & (d - 1) == 0 {
            return DivRemAction::Word(x_sign, x.magnitude().low_u64() & (d - 1));
        }
        let x_limbs = x.magnitude().as_limbs();
        return if want_quotient {
            let q = div_by_u64_limbs(scratch, x_limbs, d);
            DivRemAction::ScratchQuotient(q_sign, q.len())
        } else {
            DivRemAction::Word(x_sign, rem_by_u64_limbs(scratch, x_limbs, d))
        };
    }
    let y_limbs = y.magnitude().as_limbs();
    let x_limbs = x.magnitude().as_limbs();
    match crate::bigint::cmp_slices(x_limbs, y_limbs) {
        Ordering::Less => {
            return if want_quotient {
                DivRemAction::Zero
            } else {
                DivRemAction::KeepLeft
            };
        }
        Ordering::Equal => {
            return if want_quotient {
                DivRemAction::Word(q_sign, 1)
            } else {
                DivRemAction::Zero
            };
        }
        Ordering::Greater => {}
    }
    let divisor_len = y_limbs.len();
    if divisor_len > MAX_DIVISOR_LIMBS {
        return DivRemAction::FallbackLarge;
    }
    if !want_quotient && (2..=bigint_mod::MAX_MODULUS_LIMBS).contains(&divisor_len) {
        let top = y_limbs[divisor_len - 1];
        if top & top.wrapping_add(1) == 0 && x_limbs.len() <= 2 * divisor_len {
            return DivRemAction::TryPseudoMersenne;
        }
    }
    if want_quotient {
        let q = div_long_limbs(scratch, x_limbs, y_limbs);
        DivRemAction::ScratchQuotient(q_sign, q.len())
    } else {
        let r = rem_long_limbs(scratch, x_limbs, y_limbs);
        DivRemAction::ScratchDividend(x_sign, r.len())
    }
}

pub(crate) fn div_or_rem_into_heap(
    heap: &mut Heap,
    scratch: &mut DivisionScratch,
    left: Value,
    right: Value,
    want_quotient: bool,
) -> Result<Value, DivFastErr> {
    let action = {
        let Some((x, y)) = lookup_bigints(heap, left, right) else {
            return Err(DivFastErr::Invalid);
        };
        if y.is_zero() {
            return Err(DivFastErr::DivByZero);
        }
        if x.is_zero() {
            DivRemAction::KeepLeft
        } else {
            compute_action(x, y, want_quotient, scratch)
        }
    };
    match action {
        DivRemAction::KeepLeft => Ok(left),
        DivRemAction::Zero => Ok(Value::from_bigint(heap.alloc_bigint_u64(Sign::Zero, 0))),
        DivRemAction::Word(sign, word) => Ok(Value::from_bigint(heap.alloc_bigint_u64(sign, word))),
        DivRemAction::ScratchQuotient(sign, len) => {
            let id = heap.alloc_bigint_from_slice(sign, &scratch.quotient[..len]);
            scratch.release_large_buffers();
            Ok(Value::from_bigint(id))
        }
        DivRemAction::ScratchDividend(sign, len) => {
            let id = heap.alloc_bigint_from_slice(sign, &scratch.dividend[..len]);
            scratch.release_large_buffers();
            Ok(Value::from_bigint(id))
        }
        DivRemAction::NegLeft => neg_left(heap, left),
        DivRemAction::TryPseudoMersenne => {
            if let Some(value) = try_pm_rem_into_heap(heap, left, right) {
                return Ok(value);
            }
            let (sign, len) = {
                let Some((x, y)) = lookup_bigints(heap, left, right) else {
                    return Err(DivFastErr::Invalid);
                };
                let r = rem_long_limbs(scratch, x.magnitude().as_limbs(), y.magnitude().as_limbs());
                (x.sign(), r.len())
            };
            let id = heap.alloc_bigint_from_slice(sign, &scratch.dividend[..len]);
            scratch.release_large_buffers();
            Ok(Value::from_bigint(id))
        }
        DivRemAction::FallbackLarge => fallback_large(heap, scratch, left, right, want_quotient),
    }
}

#[inline(never)]
fn try_pm_rem_into_heap(heap: &mut Heap, left: Value, right: Value) -> Option<Value> {
    let (sign, out) = {
        let (x, y) = lookup_bigints(heap, left, right)?;
        let y_limbs = y.magnitude().as_limbs();
        let n = y_limbs.len();
        if !(2..=bigint_mod::MAX_MODULUS_LIMBS).contains(&n) {
            return None;
        }
        let top = y_limbs[n - 1];
        if top & top.wrapping_add(1) != 0 {
            return None;
        }
        let x_limbs = x.magnitude().as_limbs();
        if x_limbs.len() > 2 * n {
            return None;
        }
        let mut out = ArrayVec::<u64, { bigint_mod::MAX_MODULUS_LIMBS }>::new();
        if !bigint_mod::reduce_slices(x_limbs, y_limbs, &mut out) {
            return None;
        }
        (x.sign(), out)
    };
    let id = heap.alloc_bigint_from_slice(sign, &out);
    Some(Value::from_bigint(id))
}

#[cold]
#[inline(never)]
fn neg_left(heap: &mut Heap, left: Value) -> Result<Value, DivFastErr> {
    let negated = {
        let Some(x) = heap.bigints.get_raw(left.bigint_raw_unchecked()) else {
            return Err(DivFastErr::Invalid);
        };
        let sign = match x.sign() {
            Sign::Plus => Sign::Minus,
            Sign::Minus => Sign::Plus,
            Sign::Zero => Sign::Zero,
        };
        BigInt::from_biguint(sign, x.magnitude().clone())
    };
    Ok(Value::from_bigint(heap.alloc_bigint(negated)))
}

#[cold]
#[inline(never)]
fn fallback_large(
    heap: &mut Heap,
    scratch: &mut DivisionScratch,
    left: Value,
    right: Value,
    want_quotient: bool,
) -> Result<Value, DivFastErr> {
    let result = {
        let Some((x, y)) = lookup_bigints(heap, left, right) else {
            return Err(DivFastErr::Invalid);
        };
        div_or_rem(scratch, x, y, want_quotient)
    };
    Ok(Value::from_bigint(heap.alloc_bigint(result)))
}

fn quotient_sign(x: &BigInt, y: &BigInt) -> Sign {
    if x.sign() == y.sign() {
        Sign::Plus
    } else {
        Sign::Minus
    }
}

fn from_u64_word(sign: Sign, value: u64) -> BigInt {
    if value == 0 {
        return BigInt::ZERO;
    }
    BigInt::from_biguint(sign, BigUint::from(value))
}

/// Computes `floor((2^128 - 1) / d) - 2^64` for normalized `d >= 2^63` in two 32-bit steps so
/// WebAssembly uses two `i64.div_u` instructions instead of software `u128` division.
fn reciprocal_u64(d: u64) -> u64 {
    let d_hi = d >> 32;
    let d_lo = d & 0xffff_ffff;
    let rem0 = !d;
    let mut q1 = rem0 / d_hi;
    let r1 = rem0 - q1 * d_hi;
    let mut rem1 = (u128::from(r1) << 32) | u128::from(u32::MAX);
    let sub1 = u128::from(q1 * d_lo);
    if rem1 < sub1 {
        q1 -= 1;
        rem1 += u128::from(d);
        if rem1 < sub1 {
            q1 -= 1;
            rem1 += u128::from(d);
        }
    }
    let rem1 = (rem1 - sub1) as u64;
    let mut q0 = if (rem1 >> 32) < d_hi {
        rem1 / d_hi
    } else {
        u64::from(u32::MAX)
    };
    let r0 = rem1 - q0 * d_hi;
    let mut rem2 = (u128::from(r0) << 32) | u128::from(u32::MAX);
    let sub2 = u128::from(q0 * d_lo);
    if rem2 < sub2 {
        q0 -= 1;
        rem2 += u128::from(d);
        if rem2 < sub2 {
            q0 -= 1;
        }
    }
    (q1 << 32) | q0
}

/// Moller and Granlund algorithm 4: divides `(u1, u0)` by normalized `d >= 2^63` with `u1 < d`,
/// using `v = floor((2^128 - 1) / d) - 2^64`.
#[inline(always)]
fn div_by_reciprocal_u64(u1: u64, u0: u64, d: u64, v: u64) -> (u64, u64) {
    let (p_hi, p_lo) = mul_wide(v, u1);
    let (q0, carry) = p_lo.overflowing_add(u0);
    let mut q1 = p_hi
        .wrapping_add(u1)
        .wrapping_add(u64::from(carry))
        .wrapping_add(1);
    let mut r = u0.wrapping_sub(q1.wrapping_mul(d));
    if r > q0 {
        q1 = q1.wrapping_sub(1);
        r = r.wrapping_add(d);
    }
    if r >= d {
        q1 = q1.wrapping_add(1);
        r = r.wrapping_sub(d);
    }
    (q1, r)
}

#[inline(never)]
fn rem_by_u64_limbs(scratch: &mut DivisionScratch, x_slice: &[u64], d: u64) -> u64 {
    if d & (d - 1) == 0 {
        return x_slice.first().copied().unwrap_or(0) & (d - 1);
    }
    let shift = d.leading_zeros();
    let d_norm = d << shift;
    let reciprocal = scratch.u64_reciprocal_for(d_norm);
    let mut iter = x_slice.iter().rev().copied();
    let mut cur = iter.next().unwrap_or(0);
    let mut rem = if shift == 0 { 0 } else { cur >> (64 - shift) };
    for next in iter {
        let shifted = if shift == 0 {
            cur
        } else {
            (cur << shift) | (next >> (64 - shift))
        };
        let (_, next_rem) = div_by_reciprocal_u64(rem, shifted, d_norm, reciprocal);
        rem = next_rem;
        cur = next;
    }
    let (_, final_rem) = div_by_reciprocal_u64(rem, cur << shift, d_norm, reciprocal);
    final_rem >> shift
}

#[inline(never)]
fn div_by_u64_limbs<'a>(scratch: &'a mut DivisionScratch, x_slice: &[u64], d: u64) -> &'a [u64] {
    let x_len = x_slice.len();
    if d & (d - 1) == 0 {
        let shift = d.trailing_zeros();
        if scratch.quotient.len() < x_len {
            scratch.quotient.resize(x_len, 0);
        }
        if x_len == 0 {
            return &scratch.quotient[..0];
        }
        let dst = &mut scratch.quotient[..x_len];
        if shift == 0 {
            dst.copy_from_slice(x_slice);
        } else {
            let inv = 64 - shift;
            for i in 0..x_len - 1 {
                dst[i] = (x_slice[i] >> shift) | (x_slice[i + 1] << inv);
            }
            dst[x_len - 1] = x_slice[x_len - 1] >> shift;
        }
        return &scratch.quotient[..x_len];
    }
    let shift = d.leading_zeros();
    let d_norm = d << shift;
    let reciprocal = scratch.u64_reciprocal_for(d_norm);
    if scratch.quotient.len() < x_len {
        scratch.quotient.resize(x_len, 0);
    }
    let mut iter = x_slice.iter().rev().copied();
    let mut cur = iter.next().unwrap_or(0);
    let mut rem = if shift == 0 { 0 } else { cur >> (64 - shift) };
    let mut idx = x_len.saturating_sub(1);
    for next in iter {
        let shifted = if shift == 0 {
            cur
        } else {
            (cur << shift) | (next >> (64 - shift))
        };
        let (q, next_rem) = div_by_reciprocal_u64(rem, shifted, d_norm, reciprocal);
        scratch.quotient[idx] = q;
        rem = next_rem;
        cur = next;
        idx -= 1;
    }
    if x_len > 0 {
        let (q0, _) = div_by_reciprocal_u64(rem, cur << shift, d_norm, reciprocal);
        scratch.quotient[0] = q0;
    }
    &scratch.quotient[..x_len]
}

fn normalize_divisor(raw: &[u64], shift: u32, out: &mut [u64]) {
    if shift == 0 {
        out.copy_from_slice(raw);
        return;
    }
    let mut carry = 0u64;
    for (dst, &src) in out.iter_mut().zip(raw) {
        *dst = (src << shift) | carry;
        carry = src >> (64 - shift);
    }
}

fn prepare_divisor(scratch: &mut DivisionScratch, y_digits: &[u64], n: usize) {
    if scratch.divisor_raw.as_slice() == y_digits {
        return;
    }
    scratch.divisor_raw.clear();
    scratch.divisor_raw.extend_from_slice(y_digits);
    let shift = y_digits[n - 1].leading_zeros();
    scratch.divisor_shift = shift;
    if scratch.divisor.len() < n {
        scratch.divisor.resize(n, 0);
    }
    normalize_divisor(&scratch.divisor_raw, shift, &mut scratch.divisor[..n]);
    scratch.divisor_reciprocal = reciprocal_u64(scratch.divisor[n - 1]);
}

/// Loads `x << shift` bitwise-inverted into `out` so the inner subtract-multiply loop becomes a
/// carry-propagating addition without extra borrow comparisons.
fn load_dividend_inverted(x_digits: &[u64], shift: u32, out: &mut [u64]) {
    let len = x_digits.len();
    if shift == 0 {
        for (slot, &limb) in out[..len].iter_mut().zip(x_digits) {
            *slot = !limb;
        }
        out[len] = !0u64;
        return;
    }
    let mut carry = 0u64;
    for (slot, &limb) in out[..len].iter_mut().zip(x_digits) {
        *slot = !((limb << shift) | carry);
        carry = limb >> (64 - shift);
    }
    out[len] = !carry;
}

#[inline(always)]
fn refine_quotient(u1: u64, u0: u64, w2: u64, d_top: u64, d_next: u64, reciprocal: u64) -> u64 {
    let (mut q, mut r, mut overflow) = if u1 < d_top {
        let (q, r) = div_by_reciprocal_u64(u1, u0, d_top, reciprocal);
        (q, r, false)
    } else {
        let (r, overflow) = u0.overflowing_add(d_top);
        (u64::MAX, r, overflow)
    };
    while !overflow {
        let (p_hi, p_lo) = mul_wide(q, d_next);
        if p_hi < r || (p_hi == r && p_lo <= w2) {
            break;
        }
        q -= 1;
        let (next_r, wrapped) = r.overflowing_add(d_top);
        r = next_r;
        overflow = wrapped;
    }
    q
}

#[inline(always)]
fn sub_mul_inverted(lower: &mut [u64], divisor: &[u64], q: u64) -> u64 {
    let q_lo = q & 0xffff_ffff;
    let q_hi = q >> 32;
    let mut borrow = 0u64;
    for (slot, &digit) in lower.iter_mut().zip(divisor.iter()) {
        let d_lo = digit & 0xffff_ffff;
        let d_hi = digit >> 32;
        let p00 = q_lo * d_lo;
        let p01 = q_lo * d_hi;
        let p10 = q_hi * d_lo;
        let p11 = q_hi * d_hi;
        let mid = (p00 >> 32) + (p01 & 0xffff_ffff) + (p10 & 0xffff_ffff);
        let prod_lo = (p00 & 0xffff_ffff) | (mid << 32);
        let prod_hi = p11 + (p01 >> 32) + (p10 >> 32) + (mid >> 32);
        let (sum_lo, c1) = prod_lo.overflowing_add(*slot);
        let sum_hi = prod_hi + u64::from(c1);
        let (res_lo, c2) = sum_lo.overflowing_add(borrow);
        *slot = res_lo;
        borrow = sum_hi + u64::from(c2);
    }
    borrow
}

#[cold]
#[inline(never)]
fn add_back_inverted(lower: &mut [u64], divisor: &[u64]) -> u64 {
    let mut sub_borrow = 0u64;
    for (slot, &digit) in lower.iter_mut().zip(divisor.iter()) {
        let (d1, b1) = slot.overflowing_sub(digit);
        let (d2, b2) = d1.overflowing_sub(sub_borrow);
        *slot = d2;
        sub_borrow = u64::from(b1) + u64::from(b2);
    }
    sub_borrow
}

#[inline(never)]
fn rem_long_limbs<'a>(
    scratch: &'a mut DivisionScratch,
    x_slice: &[u64],
    y_digits: &[u64],
) -> &'a [u64] {
    let n = y_digits.len();
    let x_len = x_slice.len();
    let m = x_len - n;
    prepare_divisor(scratch, y_digits, n);
    let shift = scratch.divisor_shift;
    let reciprocal = scratch.divisor_reciprocal;
    if scratch.dividend.len() < x_len + 1 {
        scratch.dividend.resize(x_len + 1, 0);
    }
    load_dividend_inverted(x_slice, shift, &mut scratch.dividend[..x_len + 1]);
    let divisor = &scratch.divisor[..n];
    let dividend = &mut scratch.dividend[..x_len + 1];
    let d_top = divisor[n - 1];
    let d_next = divisor[n - 2];
    for j in (0..=m).rev() {
        let window = &mut dividend[j..=j + n];
        let u1 = !window[n];
        let u0 = !window[n - 1];
        let w2 = !window[n - 2];
        let mut q = refine_quotient(u1, u0, w2, d_top, d_next, reciprocal);
        if q != 0 {
            let borrow = sub_mul_inverted(&mut window[..n], divisor, q);
            if u1 < borrow {
                q -= 1;
                let sub_borrow = add_back_inverted(&mut window[..n], divisor);
                debug_assert_eq!(borrow - sub_borrow, u1);
            }
        }
    }
    let rem = &mut dividend[..n];
    if shift == 0 {
        for slot in rem.iter_mut() {
            *slot = !*slot;
        }
    } else {
        for i in 0..n - 1 {
            let cur = !rem[i];
            let next = !rem[i + 1];
            rem[i] = (cur >> shift) | (next << (64 - shift));
        }
        rem[n - 1] = (!rem[n - 1]) >> shift;
    }
    &scratch.dividend[..n]
}

#[inline(never)]
fn div_long_limbs<'a>(
    scratch: &'a mut DivisionScratch,
    x_slice: &[u64],
    y_digits: &[u64],
) -> &'a [u64] {
    let n = y_digits.len();
    let x_len = x_slice.len();
    let m = x_len - n;
    prepare_divisor(scratch, y_digits, n);
    let shift = scratch.divisor_shift;
    let reciprocal = scratch.divisor_reciprocal;
    if scratch.dividend.len() < x_len + 1 {
        scratch.dividend.resize(x_len + 1, 0);
    }
    load_dividend_inverted(x_slice, shift, &mut scratch.dividend[..x_len + 1]);
    if scratch.quotient.len() < m + 1 {
        scratch.quotient.resize(m + 1, 0);
    }
    let divisor = &scratch.divisor[..n];
    let dividend = &mut scratch.dividend[..x_len + 1];
    let quotient = &mut scratch.quotient[..=m];
    let d_top = divisor[n - 1];
    let d_next = divisor[n - 2];
    for j in (0..=m).rev() {
        let window = &mut dividend[j..=j + n];
        let u1 = !window[n];
        let u0 = !window[n - 1];
        let w2 = !window[n - 2];
        let mut q = refine_quotient(u1, u0, w2, d_top, d_next, reciprocal);
        if q != 0 {
            let borrow = sub_mul_inverted(&mut window[..n], divisor, q);
            if u1 < borrow {
                q -= 1;
                let sub_borrow = add_back_inverted(&mut window[..n], divisor);
                debug_assert_eq!(borrow - sub_borrow, u1);
            }
        }
        quotient[j] = q;
    }
    &scratch.quotient[..=m]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn limb(&mut self) -> u64 {
            match self.next() % 9 {
                0 | 1 => self.next(),
                2 => 0,
                3 => 1,
                4 => u64::from(u32::MAX),
                5 => 1u64 << 32,
                6 => (1u64 << 63) - 1,
                7 => 1u64 << 63,
                _ => u64::MAX,
            }
        }
    }

    fn biguint_from_u64_limbs(limbs: &[u64]) -> BigUint {
        let mut digits = Vec::with_capacity(limbs.len() * 2);
        for &limb in limbs {
            digits.push(limb as u32);
            digits.push((limb >> 32) as u32);
        }
        BigUint::new(digits)
    }

    fn fixed_magnitude(limbs: usize, seed: u64) -> BigUint {
        let mut words = Vec::with_capacity(limbs);
        for index in 0..limbs {
            let mixed = seed
                .wrapping_add((index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                .rotate_left(17)
                | 1;
            words.push(mixed);
        }
        words[limbs - 1] |= 1u64 << 63;
        biguint_from_u64_limbs(&words)
    }

    fn check_all_signs(scratch: &mut DivisionScratch, x_mag: &BigUint, y_mag: &BigUint) {
        for (x_sign, y_sign) in [
            (Sign::Plus, Sign::Plus),
            (Sign::Plus, Sign::Minus),
            (Sign::Minus, Sign::Plus),
            (Sign::Minus, Sign::Minus),
        ] {
            let x = BigInt::from_biguint(x_sign, x_mag.clone());
            let y = BigInt::from_biguint(y_sign, y_mag.clone());
            assert_eq!(rem(scratch, &x, &y), &x % &y, "rem {x} % {y}");
            assert_eq!(div(scratch, &x, &y), &x / &y, "div {x} / {y}");
        }
    }

    #[test]
    fn edge_values_match_bigint() {
        let mut scratch = DivisionScratch::default();
        let zero = BigUint::ZERO;
        for y_mag in [
            BigUint::from(1u64),
            BigUint::from(10u64),
            BigUint::from(u64::MAX),
            (BigUint::from(1u64) << 129u32) + BigUint::from(7u64),
            (BigUint::from(1u64) << 4095u32) + BigUint::from(19u64),
        ] {
            check_all_signs(&mut scratch, &zero, &y_mag);
        }
        for limbs in [1usize, 2, 3, 8, 64] {
            let y_mag = fixed_magnitude(limbs, 0x1234_5678_9abc_def0);
            let smaller = &y_mag - &BigUint::ONE;
            check_all_signs(&mut scratch, &y_mag, &y_mag);
            check_all_signs(&mut scratch, &smaller, &y_mag);
            check_all_signs(&mut scratch, &BigUint::from(1u64), &y_mag);
        }
        let divisors = [
            1u64,
            2,
            3,
            10,
            u64::from(u32::MAX),
            1u64 << 32,
            (1u64 << 63) - 1,
            1u64 << 63,
            u64::MAX - 1,
            u64::MAX,
        ];
        for &d in &divisors {
            let y_mag = BigUint::from(d);
            for limbs in [1usize, 2, 3, 8, 65] {
                let x_mag = fixed_magnitude(limbs, d ^ (limbs as u64));
                check_all_signs(&mut scratch, &x_mag, &y_mag);
            }
        }
        let mut powers = Vec::new();
        for bit in [1u32, 31, 32, 33, 62, 63, 64, 65, 127, 128, 129] {
            let base = BigUint::from(1u64) << bit;
            powers.push(base.clone());
            powers.push(&base - &BigUint::ONE);
            powers.push(&base + &BigUint::ONE);
        }
        for x_mag in &powers {
            for y_mag in &powers {
                if y_mag == &BigUint::ZERO {
                    continue;
                }
                check_all_signs(&mut scratch, x_mag, y_mag);
            }
        }
        let x_mag = fixed_magnitude(9, 0xfeed_face_cafe_beef);
        let d1 = fixed_magnitude(4, 0x1111_2222_3333_4444);
        let d2 = fixed_magnitude(4, 0x5555_6666_7777_8888);
        assert_ne!(d1, d2);
        for _ in 0..2 {
            check_all_signs(&mut scratch, &x_mag, &d1);
            check_all_signs(&mut scratch, &x_mag, &d2);
        }
        let big_divisor = BigUint::from(1u64) << 4160u32;
        let big_dividend = fixed_magnitude(130, 0x0f0f_0f0f_0f0f_0f0f);
        check_all_signs(&mut scratch, &big_dividend, &big_divisor);
    }

    #[test]
    fn add_back_correction_matches_bigint() {
        let mut scratch = DivisionScratch::default();
        for d0 in [1u64, 1u64 << 63, u64::MAX] {
            for sh in [0u32, 1, 7, 31, 32, 62] {
                let y_mag =
                    BigUint::new(vec![d0 as u32, (d0 >> 32) as u32, 0, 0, 1, 0x8000_0000]) >> sh;
                let x_mag =
                    BigUint::new(vec![0, 0, 0, 0, 0xffff_ffff, 0x7fff_ffff, 0, 0x8000_0000]) >> sh;
                check_all_signs(&mut scratch, &x_mag, &y_mag);
            }
        }
    }

    fn random_limbs(rng: &mut XorShift, count: usize) -> Vec<u64> {
        (0..count).map(|_| rng.limb()).collect()
    }

    #[test]
    fn random_pairs_up_to_4096_bits_match_bigint() {
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        let mut scratch = DivisionScratch::default();
        for _ in 0..1000 {
            let divisor_limbs = (rng.next() as usize % 65) + 1;
            let max_dividend_limbs = (64 + 2 * divisor_limbs).min(128);
            let dividend_limbs = (rng.next() as usize % max_dividend_limbs) + 1;
            let mut y_limbs = random_limbs(&mut rng, divisor_limbs);
            let top = divisor_limbs - 1;
            if y_limbs[top] == 0 {
                y_limbs[top] = 1;
            }
            let x_limbs = random_limbs(&mut rng, dividend_limbs);
            let x_mag = biguint_from_u64_limbs(&x_limbs);
            let y_mag = biguint_from_u64_limbs(&y_limbs);
            check_all_signs(&mut scratch, &x_mag, &y_mag);
        }
    }

    #[test]
    fn reciprocal_and_division_match_u128() {
        let boundary_divisors = [
            1u64 << 63,
            (1u64 << 63) + 1,
            (1u64 << 63) + u64::from(u32::MAX),
            u64::MAX - 1,
            u64::MAX,
        ];
        for d in boundary_divisors {
            let v = reciprocal_u64(d);
            let expected_v = ((u128::MAX / u128::from(d)) - (1u128 << 64)) as u64;
            assert_eq!(v, expected_v, "reciprocal {d}");
            for u1 in [0, 1, d - 1] {
                for u0 in [0, 1, d - 1, d, u64::MAX] {
                    let numerator = (u128::from(u1) << 64) | u128::from(u0);
                    let expected = (
                        (numerator / u128::from(d)) as u64,
                        (numerator % u128::from(d)) as u64,
                    );
                    assert_eq!(
                        div_by_reciprocal_u64(u1, u0, d, v),
                        expected,
                        "{u1} {u0} {d}"
                    );
                }
            }
        }
        let mut rng = XorShift(0x243f_6a88_85a3_08d3);
        for _ in 0..10_000 {
            let d = rng.next() | (1u64 << 63);
            let v = reciprocal_u64(d);
            let expected_v = ((u128::MAX / u128::from(d)) - (1u128 << 64)) as u64;
            assert_eq!(v, expected_v, "reciprocal {d}");
            let u1 = rng.next() % d;
            let u0 = rng.next();
            let numerator = (u128::from(u1) << 64) | u128::from(u0);
            let expected = (
                (numerator / u128::from(d)) as u64,
                (numerator % u128::from(d)) as u64,
            );
            assert_eq!(
                div_by_reciprocal_u64(u1, u0, d, v),
                expected,
                "{u1} {u0} {d}"
            );
        }
    }
}
