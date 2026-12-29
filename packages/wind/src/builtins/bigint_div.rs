// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! BigInt division and remainder on 64-bit limbs with reusable scratch buffers and divisor
//! caching.

use core::cmp::Ordering;
use alloc::vec::Vec;

use crate::bigint::{
    BigInt, BigIntOverflow, Sign, mul_schoolbook_into, mul_wide, sqr_schoolbook_into, trim_slice,
};
#[cfg(test)]
use crate::bigint::BigUint;

const MAX_CACHED_LIMBS: usize = 2048;
const MAX_DIVISOR_LIMBS: usize = 64;

#[derive(Clone, Copy)]
struct Divisor<'a> {
    limbs: &'a [u64],
    id: u32,
    gc_count: u64,
}

/// Scratch buffers and cached normalized divisors kept between calls so each division allocates
/// only its result and avoids repeating normalization for the same modulus.
#[derive(Clone, Default)]
pub(crate) struct DivisionScratch {
    dividend: Vec<u64>,
    divisor: Vec<u64>,
    divisor_raw: Vec<u64>,
    quotient: Vec<u64>,
    product: Vec<u64>,
    pub(crate) small_out: [u64; 12],
    divisor_shift: u32,
    divisor_reciprocal: u64,
    divisor_id: u32,
    divisor_gc: u64,
    u64_divisor: u64,
    u64_reciprocal: u64,
}

impl DivisionScratch {
    pub(crate) fn release_large_buffers(&mut self) {
        for buffer in [&mut self.dividend, &mut self.quotient, &mut self.product] {
            if buffer.capacity() > MAX_CACHED_LIMBS {
                *buffer = Vec::new();
            }
        }
    }

    pub(crate) fn dividend_slice(&self, len: usize) -> &[u64] {
        &self.dividend[..len]
    }
    pub(crate) fn quotient_slice(&self, len: usize) -> &[u64] {
        &self.quotient[..len]
    }

    pub(crate) fn product_slice(&self, len: usize) -> &[u64] {
        &self.product[..len]
    }
    pub(crate) fn product_buf_mut(&mut self) -> &mut Vec<u64> {
        &mut self.product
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

pub(crate) enum DivOutcome {
    Left,
    Zero,
    Word(Sign, u64),
    Small(Sign, u8),
    Dividend(Sign, usize),
    Quotient(Sign, usize),
    Product(Sign, usize),
    NegLeft,
    Big(BigInt),
}

#[inline(always)]
fn ensure_len(buf: &mut Vec<u64>, need: usize) {
    if buf.len() < need {
        ensure_len_grow(buf, need);
    }
}

#[cold]
#[inline(never)]
fn ensure_len_grow(buf: &mut Vec<u64>, need: usize) {
    buf.resize(need, 0);
}

#[inline]
pub(crate) fn try_rem_fast_into(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    y_id: u32,
    gc_count: u64,
) -> Result<DivOutcome, BigIntOverflow> {
    div_or_rem_fast(scratch, x, y, false, y_id, gc_count)
}
#[inline]
pub(crate) fn try_div_fast_into(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    y_id: u32,
    gc_count: u64,
) -> Result<DivOutcome, BigIntOverflow> {
    div_or_rem_fast(scratch, x, y, true, y_id, gc_count)
}

#[cfg(test)]
pub(crate) fn try_rem_fast(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    y_id: u32,
    gc_count: u64,
) -> Result<Option<BigInt>, BigIntOverflow> {
    let outcome = try_rem_fast_into(scratch, x, y, y_id, gc_count)?;
    materialize_outcome(scratch, outcome, x)
}
#[cfg(test)]
pub(crate) fn try_div_fast(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    y_id: u32,
    gc_count: u64,
) -> Result<BigInt, BigIntOverflow> {
    let outcome = try_div_fast_into(scratch, x, y, y_id, gc_count)?;
    Ok(materialize_outcome(scratch, outcome, x)?.unwrap_or_else(|| x.clone()))
}

pub(crate) fn try_rem(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
) -> Result<BigInt, BigIntOverflow> {
    div_or_rem(scratch, x, y, false)
}

pub(crate) fn try_div(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
) -> Result<BigInt, BigIntOverflow> {
    div_or_rem(scratch, x, y, true)
}

fn div_or_rem(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    want_quotient: bool,
) -> Result<BigInt, BigIntOverflow> {
    if y.is_zero() {
        return Err(BigIntOverflow);
    }
    if x.is_zero() {
        return Ok(if want_quotient {
            BigInt::ZERO
        } else {
            x.clone()
        });
    }
    let outcome = div_or_rem_fast(scratch, x, y, want_quotient, 0, 0)?;
    Ok(materialize_outcome(scratch, outcome, x)?.unwrap_or_else(|| x.clone()))
}

fn materialize_outcome(
    scratch: &mut DivisionScratch,
    outcome: DivOutcome,
    x: &BigInt,
) -> Result<Option<BigInt>, BigIntOverflow> {
    let value = match outcome {
        DivOutcome::Left => return Ok(None),
        DivOutcome::Zero => BigInt::ZERO,
        DivOutcome::Word(sign, word) => BigInt::from_u64_word(sign, word),
        DivOutcome::Small(sign, len) => {
            BigInt::try_from_u64_slice(sign, &scratch.small_out[..len as usize])?
        }
        DivOutcome::Dividend(sign, len) => {
            BigInt::try_from_u64_slice(sign, scratch.dividend_slice(len))?
        }
        DivOutcome::Quotient(sign, len) => {
            BigInt::try_from_u64_slice(sign, scratch.quotient_slice(len))?
        }
        DivOutcome::Product(sign, len) => {
            BigInt::try_from_u64_slice(sign, scratch.product_slice(len))?
        }
        DivOutcome::NegLeft => -x,
        DivOutcome::Big(value) => value,
    };
    scratch.release_large_buffers();
    Ok(Some(value))
}

fn div_or_rem_fast(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    want_quotient: bool,
    y_id: u32,
    gc_count: u64,
) -> Result<DivOutcome, BigIntOverflow> {
    if y.is_zero() {
        return Err(BigIntOverflow);
    }
    if let Some(d) = y.magnitude().to_u64() {
        if let Some(a) = x.magnitude().to_u64() {
            if a < d {
                return Ok(if want_quotient {
                    DivOutcome::Zero
                } else {
                    DivOutcome::Left
                });
            }
            return Ok(if want_quotient {
                DivOutcome::Word(quotient_sign(x, y), a / d)
            } else {
                DivOutcome::Word(x.sign(), a % d)
            });
        }
        let Some(x_slice) = x.magnitude().heap_limbs() else {
            return Err(BigIntOverflow);
        };
        if d & (d - 1) == 0 {
            if !want_quotient {
                return Ok(DivOutcome::Word(x.sign(), x_slice[0] & (d - 1)));
            }
            if d == 1 {
                return Ok(if y.sign() == Sign::Plus {
                    DivOutcome::Left
                } else {
                    DivOutcome::NegLeft
                });
            }
            return div_by_pow2_u64(scratch, x_slice, d.trailing_zeros(), quotient_sign(x, y));
        }
        return if want_quotient {
            div_by_u64(scratch, quotient_sign(x, y), x_slice, d)
        } else {
            Ok(rem_by_u64(scratch, x.sign(), x_slice, d))
        };
    }
    let Some(y_slice) = y.magnitude().heap_limbs() else {
        return Err(BigIntOverflow);
    };
    let divisor_len = y_slice.len();
    let Some(x_slice) = x.magnitude().heap_limbs() else {
        return Ok(if want_quotient {
            DivOutcome::Zero
        } else {
            DivOutcome::Left
        });
    };
    match cmp_slices(x_slice, y_slice) {
        Ordering::Less => {
            return Ok(if want_quotient {
                DivOutcome::Zero
            } else {
                DivOutcome::Left
            });
        }
        Ordering::Equal => {
            return Ok(if want_quotient {
                DivOutcome::Word(quotient_sign(x, y), 1)
            } else {
                DivOutcome::Zero
            });
        }
        Ordering::Greater => {}
    }
    if divisor_len > MAX_DIVISOR_LIMBS {
        let value = if want_quotient {
            x.checked_div(y)?
        } else {
            x.checked_rem(y)?
        };
        return Ok(DivOutcome::Big(value));
    }
    if !want_quotient && (2..=10).contains(&divisor_len) {
        let top = y_slice[divisor_len - 1];
        if top & top.wrapping_add(1) == 0
            && (divisor_len == 2 || y_slice[divisor_len - 2] == u64::MAX)
            && let Some(len) = crate::builtins::bigint_mod::rem_slices_into(
                x_slice,
                y_slice,
                &mut scratch.small_out,
            )
        {
            return Ok(DivOutcome::Small(x.sign(), len as u8));
        }
    }
    let divisor = Divisor {
        limbs: y_slice,
        id: y_id,
        gc_count,
    };
    if want_quotient {
        div_long(scratch, quotient_sign(x, y), x_slice, divisor)
    } else {
        rem_long(scratch, x.sign(), x_slice, divisor)
    }
}

#[inline(always)]
fn cmp_slices(a: &[u64], b: &[u64]) -> Ordering {
    if a.len() != b.len() {
        return a.len().cmp(&b.len());
    }
    let mut i = a.len();
    while i > 0 {
        i -= 1;
        if a[i] != b[i] {
            return a[i].cmp(&b[i]);
        }
    }
    Ordering::Equal
}

fn quotient_sign(x: &BigInt, y: &BigInt) -> Sign {
    if x.sign() == y.sign() {
        Sign::Plus
    } else {
        Sign::Minus
    }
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
/// using `v = floor((2^128 - 1) / d) - 2^64` and zero-overflow 32-bit-half accumulation.
#[inline(always)]
fn div_by_reciprocal_u64(u1: u64, u0: u64, d: u64, v: u64) -> (u64, u64) {
    let v_lo = v & 0xffff_ffff;
    let v_hi = v >> 32;
    let u_lo = u1 & 0xffff_ffff;
    let u_hi = u1 >> 32;
    let t0 = v_lo * u_lo + (u0 & 0xffff_ffff);
    let m1 = (t0 >> 32) + (u0 >> 32) + v_lo * u_hi;
    let m2 = (m1 & 0xffff_ffff) + v_hi * u_lo;
    let q0 = (t0 & 0xffff_ffff) | (m2 << 32);
    let p_hi_c = v_hi * u_hi + (m1 >> 32) + (m2 >> 32);
    let mut q1 = p_hi_c.wrapping_add(u1).wrapping_add(1);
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
fn rem_by_u64(scratch: &mut DivisionScratch, x_sign: Sign, x_slice: &[u64], d: u64) -> DivOutcome {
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
    let value = final_rem >> shift;
    if value == 0 {
        DivOutcome::Zero
    } else {
        DivOutcome::Word(x_sign, value)
    }
}

#[inline(never)]
fn div_by_u64(
    scratch: &mut DivisionScratch,
    q_sign: Sign,
    x_slice: &[u64],
    d: u64,
) -> Result<DivOutcome, BigIntOverflow> {
    let x_len = x_slice.len();
    let shift = d.leading_zeros();
    let d_norm = d << shift;
    let reciprocal = scratch.u64_reciprocal_for(d_norm);
    ensure_len(&mut scratch.quotient, x_len);
    let quotient = &mut scratch.quotient[..x_len];
    let mut iter = x_slice.iter().rev().copied();
    let mut cur = iter.next().unwrap_or(0);
    let mut rem = if shift == 0 { 0 } else { cur >> (64 - shift) };
    let mut idx = x_len - 1;
    for next in iter {
        let shifted = if shift == 0 {
            cur
        } else {
            (cur << shift) | (next >> (64 - shift))
        };
        let (q, next_rem) = div_by_reciprocal_u64(rem, shifted, d_norm, reciprocal);
        quotient[idx] = q;
        rem = next_rem;
        cur = next;
        idx -= 1;
    }
    let (q0, _) = div_by_reciprocal_u64(rem, cur << shift, d_norm, reciprocal);
    quotient[0] = q0;
    Ok(DivOutcome::Quotient(q_sign, x_len))
}

#[inline(never)]
fn div_by_pow2_u64(
    scratch: &mut DivisionScratch,
    x_slice: &[u64],
    shift: u32,
    q_sign: Sign,
) -> Result<DivOutcome, BigIntOverflow> {
    let x_len = x_slice.len();
    let inv = 64 - shift;
    let out_len = x_len - usize::from((x_slice[x_len - 1] >> shift) == 0);
    if out_len == 1 {
        let word = (x_slice[0] >> shift) | (x_slice[1] << inv);
        return Ok(DivOutcome::Word(q_sign, word));
    }
    ensure_len(&mut scratch.quotient, out_len);
    for i in 0..x_len - 1 {
        scratch.quotient[i] = (x_slice[i] >> shift) | (x_slice[i + 1] << inv);
    }
    if out_len == x_len {
        scratch.quotient[x_len - 1] = x_slice[x_len - 1] >> shift;
    }
    Ok(DivOutcome::Quotient(q_sign, out_len))
}

pub(crate) fn try_mul_mod_fast_into(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    modulus: &BigInt,
    m_id: u32,
    gc_count: u64,
    same: bool,
) -> Result<Option<DivOutcome>, BigIntOverflow> {
    if modulus.magnitude().to_u64() == Some(1) {
        return Ok(Some(DivOutcome::Zero));
    }
    let Some(m_slice) = modulus.magnitude().heap_limbs() else {
        return Ok(None);
    };
    if m_slice.len() > MAX_DIVISOR_LIMBS {
        return Ok(None);
    }
    let prod_sign = if same || x.sign() == y.sign() {
        Sign::Plus
    } else {
        Sign::Minus
    };
    let divisor = Divisor {
        limbs: m_slice,
        id: m_id,
        gc_count,
    };
    x.magnitude().with_u64_limbs(|x_slice| {
        y.magnitude().with_u64_limbs(|y_slice| {
            mul_mod_slices(scratch, prod_sign, x_slice, y_slice, divisor, same)
        })
    })
}

#[cfg(test)]
pub(crate) fn try_mul_mod_fast(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    modulus: &BigInt,
    m_id: u32,
    gc_count: u64,
    same: bool,
) -> Result<Option<BigInt>, BigIntOverflow> {
    let outcome = try_mul_mod_fast_into(scratch, x, y, modulus, m_id, gc_count, same)?;
    match outcome {
        Some(outcome) => materialize_outcome(scratch, outcome, x),
        None => Ok(None),
    }
}

fn reduce_small_product(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    prod: &[u64],
    divisor: Divisor<'_>,
) -> Result<DivOutcome, BigIntOverflow> {
    let m_slice = divisor.limbs;
    match cmp_slices(prod, m_slice) {
        Ordering::Less => {
            scratch.small_out[..prod.len()].copy_from_slice(prod);
            return Ok(DivOutcome::Small(prod_sign, prod.len() as u8));
        }
        Ordering::Equal => return Ok(DivOutcome::Zero),
        Ordering::Greater => {}
    }
    let n = m_slice.len();
    if (2..=10).contains(&n) {
        let top = m_slice[n - 1];
        if top & top.wrapping_add(1) == 0
            && (n == 2 || m_slice[n - 2] == u64::MAX)
            && let Some(len) =
                crate::builtins::bigint_mod::rem_slices_into(prod, m_slice, &mut scratch.small_out)
        {
            return Ok(DivOutcome::Small(prod_sign, len as u8));
        }
    }
    rem_long(scratch, prod_sign, prod, divisor)
}

#[inline(never)]
fn mul_mod_4x4(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    x_slice: &[u64],
    y_slice: &[u64],
    divisor: Divisor<'_>,
    same: bool,
) -> Result<DivOutcome, BigIntOverflow> {
    let a = [x_slice[0], x_slice[1], x_slice[2], x_slice[3]];
    let buf = if same {
        crate::bigint::small::sqr_4(a)
    } else {
        let b = [y_slice[0], y_slice[1], y_slice[2], y_slice[3]];
        crate::bigint::small::mul_4x4(a, b)
    };
    reduce_small_product(scratch, prod_sign, trim_slice(&buf), divisor)
}

#[inline(never)]
fn mul_mod_6x6(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    x_slice: &[u64],
    y_slice: &[u64],
    divisor: Divisor<'_>,
) -> Result<DivOutcome, BigIntOverflow> {
    let a = [
        x_slice[0], x_slice[1], x_slice[2], x_slice[3], x_slice[4], x_slice[5],
    ];
    let b = [
        y_slice[0], y_slice[1], y_slice[2], y_slice[3], y_slice[4], y_slice[5],
    ];
    let buf = crate::bigint::small::mul_6x6(a, b);
    reduce_small_product(scratch, prod_sign, trim_slice(&buf), divisor)
}

fn mul_mod_slices(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    x_slice: &[u64],
    y_slice: &[u64],
    divisor: Divisor<'_>,
    same: bool,
) -> Result<Option<DivOutcome>, BigIntOverflow> {
    if x_slice.len() == 4 && y_slice.len() == 4 {
        return mul_mod_4x4(scratch, prod_sign, x_slice, y_slice, divisor, same).map(Some);
    }
    if x_slice.len() == 6 && y_slice.len() == 6 && !same {
        return mul_mod_6x6(scratch, prod_sign, x_slice, y_slice, divisor).map(Some);
    }
    let cap = x_slice.len() + y_slice.len();
    if cap > 2 * MAX_DIVISOR_LIMBS {
        return Ok(None);
    }
    ensure_len(&mut scratch.product, cap);
    let len = if same {
        sqr_schoolbook_into(x_slice, &mut scratch.product[..cap])
    } else {
        let (outer, inner) = if x_slice.len() <= y_slice.len() {
            (x_slice, y_slice)
        } else {
            (y_slice, x_slice)
        };
        mul_schoolbook_into(outer, inner, &mut scratch.product[..cap])
    };
    let m_slice = divisor.limbs;
    let prod_len = trim_slice(&scratch.product[..len]).len();
    let prod = &scratch.product[..prod_len];
    match cmp_slices(prod, m_slice) {
        Ordering::Less => return Ok(Some(DivOutcome::Product(prod_sign, prod_len))),
        Ordering::Equal => return Ok(Some(DivOutcome::Zero)),
        Ordering::Greater => {}
    }
    let n = m_slice.len();
    if (2..=10).contains(&n) {
        let top = m_slice[n - 1];
        if top & top.wrapping_add(1) == 0
            && (n == 2 || m_slice[n - 2] == u64::MAX)
            && let Some(len) =
                crate::builtins::bigint_mod::rem_slices_into(prod, m_slice, &mut scratch.small_out)
        {
            return Ok(Some(DivOutcome::Small(prod_sign, len as u8)));
        }
    }
    rem_long_product(scratch, prod_sign, prod_len, divisor).map(Some)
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

#[inline(always)]
fn prepare_divisor(
    scratch: &mut DivisionScratch,
    divisor: Divisor<'_>,
) -> Result<(), BigIntOverflow> {
    let n = divisor.limbs.len();
    if divisor.id != 0
        && scratch.divisor_id == divisor.id
        && scratch.divisor_gc == divisor.gc_count
        && scratch.divisor_raw.len() == n
    {
        return Ok(());
    }
    prepare_divisor_slow(scratch, divisor)
}

fn limbs_eq(a: &[u64], b: &[u64]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    for (&x, &y) in a.iter().zip(b) {
        if x != y {
            return false;
        }
    }
    true
}

#[cold]
#[inline(never)]
fn prepare_divisor_slow(
    scratch: &mut DivisionScratch,
    divisor: Divisor<'_>,
) -> Result<(), BigIntOverflow> {
    let y_digits = divisor.limbs;
    let n = y_digits.len();
    if limbs_eq(&scratch.divisor_raw, y_digits) {
        scratch.divisor_id = divisor.id;
        scratch.divisor_gc = divisor.gc_count;
        return Ok(());
    }
    scratch.divisor_raw.clear();
    scratch.divisor_raw.extend_from_slice(y_digits);
    let shift = y_digits[n - 1].leading_zeros();
    scratch.divisor_shift = shift;
    ensure_len(&mut scratch.divisor, n);
    normalize_divisor(&scratch.divisor_raw, shift, &mut scratch.divisor[..n]);
    scratch.divisor_reciprocal = reciprocal_u64(scratch.divisor[n - 1]);
    scratch.divisor_id = divisor.id;
    scratch.divisor_gc = divisor.gc_count;
    Ok(())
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

#[cold]
#[inline(never)]
fn refine_quotient_exact(
    mut q: u64,
    r: u64,
    w2: u64,
    d_top: u64,
    d_next: u64,
    after_one: bool,
) -> u64 {
    let (p_hi, p_lo) = mul_wide(q, d_next);
    if after_one {
        if p_hi > r || (p_hi == r && p_lo > w2) {
            q -= 1;
        }
        return q;
    }
    if p_hi < r || (p_hi == r && p_lo <= w2) {
        return q;
    }
    q -= 1;
    let (r2, wrapped) = r.overflowing_add(d_top);
    if wrapped {
        return q;
    }
    let (p_lo2, borrow) = p_lo.overflowing_sub(d_next);
    let p_hi2 = p_hi - u64::from(borrow);
    if p_hi2 > r2 || (p_hi2 == r2 && p_lo2 > w2) {
        q -= 1;
    }
    q
}

/// Bounds `floor(q * d_next / 2^64)` within `[p11, p11 + q_hi + dn_hi]` using one `imulq` so the
/// exact 4-mul check and `!rem[w2_idx]` load run only on the <1-in-2^30 boundary case.
#[inline(always)]
fn refine_quotient(
    u1: u64,
    u0: u64,
    rem: &[u64],
    w2_idx: usize,
    d_top: u64,
    d_next: u64,
    reciprocal: u64,
) -> u64 {
    let (mut q, r, overflow) = if u1 < d_top {
        let (q, r) = div_by_reciprocal_u64(u1, u0, d_top, reciprocal);
        (q, r, false)
    } else {
        let (r, overflow) = u0.overflowing_add(d_top);
        (u64::MAX, r, overflow)
    };
    if overflow {
        return q;
    }
    let q_hi = q >> 32;
    let dn_hi = d_next >> 32;
    let p11 = q_hi * dn_hi;
    if p11 + q_hi + dn_hi < r {
        return q;
    }
    if p11 > r {
        q -= 1;
        let (r2, wrapped) = r.overflowing_add(d_top);
        if wrapped {
            return q;
        }
        let q_hi2 = q >> 32;
        let p11_2 = q_hi2 * dn_hi;
        if p11_2 + q_hi2 + dn_hi < r2 {
            return q;
        }
        if p11_2 > r2 {
            return q - 1;
        }
        return refine_quotient_exact(q, r2, !rem[w2_idx], d_top, d_next, true);
    }
    refine_quotient_exact(q, r, !rem[w2_idx], d_top, d_next, false)
}

/// Accumulates `lower[i] + divisor[i] * q + borrow` in 32-bit halves so every intermediate sum
/// stays within `u64::MAX`, eliminating dual `overflowing_add` carry checks and register spills.
#[inline(never)]
fn sub_mul_inverted(lower: &mut [u64], divisor: &[u64], q: u64) -> u64 {
    let q_lo = q & 0xffff_ffff;
    let q_hi = q >> 32;
    let mut borrow = 0u64;
    for (slot, &digit) in lower.iter_mut().zip(divisor.iter()) {
        let d_lo = digit & 0xffff_ffff;
        let d_hi = digit >> 32;
        let s = *slot;
        let t0 = d_lo * q_lo + (s & 0xffff_ffff) + (borrow & 0xffff_ffff);
        let m1 = (t0 >> 32) + (s >> 32) + d_lo * q_hi;
        let m2 = (m1 & 0xffff_ffff) + (borrow >> 32) + d_hi * q_lo;
        *slot = (t0 & 0xffff_ffff) | (m2 << 32);
        borrow = d_hi * q_hi + (m1 >> 32) + (m2 >> 32);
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
fn rem_reduce(dividend: &mut [u64], divisor: &[u64], reciprocal: u64) {
    let n = divisor.len();
    if n < 2 || dividend.len() <= n {
        return;
    }
    let d_top = divisor[n - 1];
    let d_next = divisor[n - 2];
    let mut rem = dividend;
    while rem.len() > n {
        let hi = rem.len() - 1;
        let start = hi - n;
        let u1 = !rem[hi];
        let u0 = !rem[hi - 1];
        let q = refine_quotient(u1, u0, rem, hi - 2, d_top, d_next, reciprocal);
        if q != 0 {
            let lower = &mut rem[start..hi];
            let borrow = sub_mul_inverted(lower, divisor, q);
            if u1 < borrow {
                let sub_borrow = add_back_inverted(lower, divisor);
                debug_assert_eq!(borrow - sub_borrow, u1);
            }
        }
        rem = &mut rem[..hi];
    }
}

fn finish_rem(dividend: &mut [u64], n: usize, shift: u32, x_sign: Sign) -> DivOutcome {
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
    DivOutcome::Dividend(x_sign, n)
}

#[inline(never)]
fn rem_long(
    scratch: &mut DivisionScratch,
    x_sign: Sign,
    x_slice: &[u64],
    divisor: Divisor<'_>,
) -> Result<DivOutcome, BigIntOverflow> {
    let n = divisor.limbs.len();
    let x_len = x_slice.len();
    prepare_divisor(scratch, divisor)?;
    let shift = scratch.divisor_shift;
    let reciprocal = scratch.divisor_reciprocal;
    ensure_len(&mut scratch.dividend, x_len + 1);
    load_dividend_inverted(x_slice, shift, &mut scratch.dividend[..x_len + 1]);
    rem_reduce(
        &mut scratch.dividend[..x_len + 1],
        &scratch.divisor[..n],
        reciprocal,
    );
    Ok(finish_rem(
        &mut scratch.dividend[..x_len + 1],
        n,
        shift,
        x_sign,
    ))
}

#[inline(never)]
fn rem_long_product(
    scratch: &mut DivisionScratch,
    x_sign: Sign,
    x_len: usize,
    divisor: Divisor<'_>,
) -> Result<DivOutcome, BigIntOverflow> {
    let n = divisor.limbs.len();
    prepare_divisor(scratch, divisor)?;
    let shift = scratch.divisor_shift;
    let reciprocal = scratch.divisor_reciprocal;
    ensure_len(&mut scratch.dividend, x_len + 1);
    load_dividend_inverted(
        &scratch.product[..x_len],
        shift,
        &mut scratch.dividend[..x_len + 1],
    );
    rem_reduce(
        &mut scratch.dividend[..x_len + 1],
        &scratch.divisor[..n],
        reciprocal,
    );
    Ok(finish_rem(
        &mut scratch.dividend[..x_len + 1],
        n,
        shift,
        x_sign,
    ))
}

#[inline(never)]
fn div_long(
    scratch: &mut DivisionScratch,
    q_sign: Sign,
    x_slice: &[u64],
    divisor: Divisor<'_>,
) -> Result<DivOutcome, BigIntOverflow> {
    let n = divisor.limbs.len();
    let x_len = x_slice.len();
    let m = x_len - n;
    prepare_divisor(scratch, divisor)?;
    let shift = scratch.divisor_shift;
    let reciprocal = scratch.divisor_reciprocal;
    ensure_len(&mut scratch.dividend, x_len + 1);
    load_dividend_inverted(x_slice, shift, &mut scratch.dividend[..x_len + 1]);
    ensure_len(&mut scratch.quotient, m + 1);
    let dividend = &mut scratch.dividend[..x_len + 1];
    let quotient = &mut scratch.quotient[..=m];
    let divisor: &[u64] = &scratch.divisor[..n];
    let d_top = divisor[n - 1];
    let d_next = divisor[n - 2];
    for j in (0..=m).rev() {
        let window = &mut dividend[j..=j + n];
        let u1 = !window[n];
        let u0 = !window[n - 1];
        let mut q = refine_quotient(u1, u0, window, n - 2, d_top, d_next, reciprocal);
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
    Ok(DivOutcome::Quotient(q_sign, m + 1))
}

#[cfg(test)]
#[path = "bigint_div_tests.rs"]
mod tests;
