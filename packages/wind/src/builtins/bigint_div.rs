// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! BigInt division and remainder on 64-bit limbs with reusable scratch buffers and divisor
//! caching.

use core::cmp::Ordering;
use alloc::vec::Vec;

use crate::bigint::{
    BigInt, BigIntOverflow, BigUint, Sign, mul_schoolbook_into, sqr_schoolbook_into,
    try_vec_with_capacity, trim_slice,
};
#[cfg(any(not(target_arch = "x86_64"), test))]
use crate::bigint::mul_wide;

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
    divisor_shift: u32,
    divisor_reciprocal: u64,
    divisor_id: u32,
    divisor_gc: u64,
    #[cfg(target_arch = "x86_64")]
    barrett_mu: Vec<u64>,
    #[cfg(target_arch = "x86_64")]
    divisor_hits: u32,
    u64_divisor: u64,
    u64_reciprocal: u64,
}

impl DivisionScratch {
    fn release_large_buffers(&mut self) {
        for buffer in [&mut self.dividend, &mut self.quotient, &mut self.product] {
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
pub(crate) fn try_rem_fast(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    y_id: u32,
    gc_count: u64,
) -> Result<Option<BigInt>, BigIntOverflow> {
    div_or_rem_fast(scratch, x, y, false, y_id, gc_count)
}

#[inline]
pub(crate) fn try_div_fast(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    y_id: u32,
    gc_count: u64,
) -> Result<BigInt, BigIntOverflow> {
    div_or_rem_fast(scratch, x, y, true, y_id, gc_count).map(|value| value.unwrap_or(BigInt::ZERO))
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
    Ok(div_or_rem_fast(scratch, x, y, want_quotient, 0, 0)?.unwrap_or_else(|| x.clone()))
}

fn div_or_rem_fast(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    want_quotient: bool,
    y_id: u32,
    gc_count: u64,
) -> Result<Option<BigInt>, BigIntOverflow> {
    if y.is_zero() {
        return Err(BigIntOverflow);
    }
    if let Some(d) = y.magnitude().to_u64() {
        if let Some(a) = x.magnitude().to_u64() {
            if a < d {
                return Ok(if want_quotient {
                    Some(BigInt::ZERO)
                } else {
                    None
                });
            }
            return Ok(Some(if want_quotient {
                from_u64_word(quotient_sign(x, y), a / d)
            } else {
                from_u64_word(x.sign(), a % d)
            }));
        }
        let Some(x_slice) = x.magnitude().multi_limbs() else {
            return Err(BigIntOverflow);
        };
        if d & (d - 1) == 0 {
            if !want_quotient {
                return Ok(Some(from_u64_word(x.sign(), x_slice[0] & (d - 1))));
            }
            if d == 1 {
                return Ok(Some(if y.sign() == Sign::Plus {
                    x.clone()
                } else {
                    -x
                }));
            }
            return Ok(Some(div_by_pow2_u64(
                x_slice,
                d.trailing_zeros(),
                quotient_sign(x, y),
            )?));
        }
        if !want_quotient && d == 10 {
            return Ok(Some(rem_by_10(x.sign(), x_slice)));
        }
        let result = if want_quotient {
            div_by_u64(scratch, quotient_sign(x, y), x_slice, d)?
        } else {
            rem_by_u64(scratch, x.sign(), x_slice, d)
        };
        scratch.release_large_buffers();
        return Ok(Some(result));
    }
    let Some(y_slice) = y.magnitude().multi_limbs() else {
        return Err(BigIntOverflow);
    };
    let divisor_len = y_slice.len();
    let Some(x_slice) = x.magnitude().multi_limbs() else {
        return Ok(if want_quotient {
            Some(BigInt::ZERO)
        } else {
            None
        });
    };
    match cmp_slices(x_slice, y_slice) {
        Ordering::Less => {
            return Ok(if want_quotient {
                Some(BigInt::ZERO)
            } else {
                None
            });
        }
        Ordering::Equal => {
            return Ok(Some(if want_quotient {
                from_u64_word(quotient_sign(x, y), 1)
            } else {
                BigInt::ZERO
            }));
        }
        Ordering::Greater => {}
    }
    if !want_quotient
        && divisor_len <= 6
        && x_slice.len() <= divisor_len + 1
        && let Some(rem) = try_rem_small_sub(x.sign(), x_slice, y_slice)?
    {
        return Ok(Some(rem));
    }
    if divisor_len > MAX_DIVISOR_LIMBS {
        let value = if want_quotient {
            x.checked_div(y)?
        } else {
            x.checked_rem(y)?
        };
        return Ok(Some(value));
    }
    if !want_quotient && (2..=10).contains(&divisor_len) {
        let top = y_slice[divisor_len - 1];
        if top & top.wrapping_add(1) == 0
            && (divisor_len == 2 || y_slice[divisor_len - 2] == u64::MAX)
            && let Some(rem) = crate::builtins::bigint_mod::rem_slices(x.sign(), x_slice, y_slice)?
        {
            return Ok(Some(rem));
        }
    }
    #[cfg(target_arch = "x86_64")]
    if !want_quotient
        && let Some(rem) =
            try_rem_barrett_cached(scratch, x.sign(), x_slice, divisor_len, y_id, gc_count)?
    {
        return Ok(Some(rem));
    }
    let divisor = Divisor {
        limbs: y_slice,
        id: y_id,
        gc_count,
    };
    let result = if want_quotient {
        div_long(scratch, quotient_sign(x, y), x_slice, divisor)?
    } else {
        rem_long(scratch, x.sign(), x_slice, divisor)?
    };
    scratch.release_large_buffers();
    Ok(Some(result))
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

fn from_u64_word(sign: Sign, value: u64) -> BigInt {
    if value == 0 {
        return BigInt::ZERO;
    }
    BigInt::from_biguint(sign, BigUint::from(value))
}

#[inline(always)]
fn bigint_from_stack_6(sign: Sign, buf: [u64; 6], len: usize) -> Result<BigInt, BigIntOverflow> {
    #[cfg(target_pointer_width = "64")]
    {
        let _ = len;
        Ok(BigInt::from_inline_limbs(sign, buf))
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
        BigInt::try_from_u64_slice(sign, &buf[..len])
    }
}

// Every base-2^64 place value above limb 0 is congruent to 6 mod 10 (6^k == 6),
// avoiding reciprocal division on hot decimal trailing-zero checks.
#[inline]
fn rem_by_10(x_sign: Sign, x_slice: &[u64]) -> BigInt {
    let mut sum = 0u64;
    let mut carry = 0u64;
    for &limb in &x_slice[1..] {
        let (s, c) = sum.overflowing_add(limb);
        sum = s;
        carry += u64::from(c);
    }
    let rem = (x_slice[0] % 10 + 6 * (sum % 10) + 6 * (carry % 10)) % 10;
    from_u64_word(x_sign, rem)
}

// Field additions often land in [y, 3y), where 1-2 stack subtractions avoid full
// Barrett or pseudo-Mersenne reduction without touching DivisionScratch.
#[inline]
fn try_rem_small_sub(x_sign: Sign, x: &[u64], y: &[u64]) -> Result<Option<BigInt>, BigIntOverflow> {
    let n = y.len();
    let x_len = x.len();
    if x_len == n {
        if (x[n - 1] >> 1) > y[n - 1] {
            return Ok(None);
        }
        let mut buf = [0u64; 6];
        let mut borrow = false;
        for i in 0..n {
            let (d1, b1) = x[i].overflowing_sub(y[i]);
            let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
            buf[i] = d2;
            borrow = b1 || b2;
        }
        debug_assert!(!borrow);
        match cmp_slices(&buf[..n], y) {
            Ordering::Less => return Ok(Some(bigint_from_stack_6(x_sign, buf, n)?)),
            Ordering::Equal => return Ok(Some(BigInt::ZERO)),
            Ordering::Greater => {}
        }
        let mut borrow = false;
        for i in 0..n {
            let (d1, b1) = buf[i].overflowing_sub(y[i]);
            let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
            buf[i] = d2;
            borrow = b1 || b2;
        }
        debug_assert!(!borrow);
        return match cmp_slices(&buf[..n], y) {
            Ordering::Less => Ok(Some(bigint_from_stack_6(x_sign, buf, n)?)),
            Ordering::Equal => Ok(Some(BigInt::ZERO)),
            Ordering::Greater => Ok(None),
        };
    }
    if x_len == n + 1 && x[n] == 1 && x[n - 1] < y[n - 1] {
        let mut buf = [0u64; 6];
        let mut borrow = false;
        for i in 0..n {
            let (d1, b1) = x[i].overflowing_sub(y[i]);
            let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
            buf[i] = d2;
            borrow = b1 || b2;
        }
        debug_assert!(borrow);
        return match cmp_slices(&buf[..n], y) {
            Ordering::Less => Ok(Some(bigint_from_stack_6(x_sign, buf, n)?)),
            Ordering::Equal => Ok(Some(BigInt::ZERO)),
            Ordering::Greater => Ok(None),
        };
    }
    Ok(None)
}

/// Computes `floor((2^128 - 1) / d) - 2^64` for normalized `d >= 2^63` in two 32-bit steps so
/// WebAssembly uses two `i64.div_u` instructions instead of software `u128` division.
const fn reciprocal_u64(d: u64) -> u64 {
    let d_hi = d >> 32;
    let d_lo = d & 0xffff_ffff;
    let rem0 = !d;
    let mut q1 = rem0 / d_hi;
    let r1 = rem0 - q1 * d_hi;
    let mut rem1 = ((r1 as u128) << 32) | (u32::MAX as u128);
    let sub1 = (q1 * d_lo) as u128;
    if rem1 < sub1 {
        q1 -= 1;
        rem1 += d as u128;
        if rem1 < sub1 {
            q1 -= 1;
            rem1 += d as u128;
        }
    }
    let rem1 = (rem1 - sub1) as u64;
    let mut q0 = if (rem1 >> 32) < d_hi {
        rem1 / d_hi
    } else {
        u32::MAX as u64
    };
    let r0 = rem1 - q0 * d_hi;
    let mut rem2 = ((r0 as u128) << 32) | (u32::MAX as u128);
    let sub2 = (q0 * d_lo) as u128;
    if rem2 < sub2 {
        q0 -= 1;
        rem2 += d as u128;
        if rem2 < sub2 {
            q0 -= 1;
        }
    }
    (q1 << 32) | q0
}

// Precomputes reciprocals for odd divisors below 1024 in rodata so prime trial
// division loops avoid two 64-bit divisions per cache miss on every candidate.
#[cfg(target_arch = "x86_64")]
const SMALL_ODD_RECIPROCALS: [u64; 512] = {
    let mut table = [0u64; 512];
    table[0] = reciprocal_u64(1u64 << 63);
    let mut i = 1usize;
    while i < 512 {
        let d = (2 * i + 1) as u64;
        table[i] = reciprocal_u64(d << d.leading_zeros());
        i += 1;
    }
    table
};

#[inline(always)]
fn u64_reciprocal(scratch: &mut DivisionScratch, d: u64, d_norm: u64) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if (d & 1) == 1 && d < 1024 {
        return SMALL_ODD_RECIPROCALS[(d >> 1) as usize];
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = d;
    scratch.u64_reciprocal_for(d_norm)
}

/// Moller and Granlund algorithm 4: divides `(u1, u0)` by normalized `d >= 2^63` with `u1 < d`,
/// using `v = floor((2^128 - 1) / d) - 2^64` and zero-overflow 32-bit-half accumulation.
#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(always)]
fn div_by_reciprocal_u64_portable(u1: u64, u0: u64, d: u64, v: u64) -> (u64, u64) {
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

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn div_by_reciprocal_u64(u1: u64, u0: u64, d: u64, v: u64) -> (u64, u64) {
    div_by_reciprocal_u64_portable(u1, u0, d, v)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn div_by_reciprocal_u64(u1: u64, u0: u64, d: u64, v: u64) -> (u64, u64) {
    crate::bigint::wide::div_by_reciprocal_u64(u1, u0, d, v)
}

#[inline(never)]
fn rem_by_u64(scratch: &mut DivisionScratch, x_sign: Sign, x_slice: &[u64], d: u64) -> BigInt {
    let shift = d.leading_zeros();
    let d_norm = d << shift;
    let reciprocal = u64_reciprocal(scratch, d, d_norm);
    let mut i = x_slice.len() - 1;
    let mut cur = x_slice[i];
    if shift == 0 {
        let mut rem = if cur < d {
            let r = cur;
            i -= 1;
            cur = x_slice[i];
            r
        } else {
            0
        };
        while i > 0 {
            let (_, next_rem) = div_by_reciprocal_u64(rem, cur, d_norm, reciprocal);
            rem = next_rem;
            i -= 1;
            cur = x_slice[i];
        }
        let (_, final_rem) = div_by_reciprocal_u64(rem, cur, d_norm, reciprocal);
        return from_u64_word(x_sign, final_rem);
    }
    let inv = 64 - shift;
    let mut rem = if cur < d {
        let next = x_slice[i - 1];
        let r = (cur << shift) | (next >> inv);
        cur = next;
        i -= 1;
        r
    } else {
        cur >> inv
    };
    while i > 0 {
        let next = x_slice[i - 1];
        let (_, next_rem) =
            div_by_reciprocal_u64(rem, (cur << shift) | (next >> inv), d_norm, reciprocal);
        rem = next_rem;
        cur = next;
        i -= 1;
    }
    let (_, final_rem) = div_by_reciprocal_u64(rem, cur << shift, d_norm, reciprocal);
    from_u64_word(x_sign, final_rem >> shift)
}

#[inline(always)]
fn div_by_u64_into(
    x_slice: &[u64],
    d: u64,
    d_norm: u64,
    shift: u32,
    reciprocal: u64,
    out: &mut [u64],
) {
    let mut i = x_slice.len() - 1;
    let mut cur = x_slice[i];
    if shift == 0 {
        let mut rem = if cur < d {
            out[i] = 0;
            let r = cur;
            i -= 1;
            cur = x_slice[i];
            r
        } else {
            0
        };
        while i > 0 {
            let (q, next_rem) = div_by_reciprocal_u64(rem, cur, d_norm, reciprocal);
            out[i] = q;
            rem = next_rem;
            i -= 1;
            cur = x_slice[i];
        }
        let (q0, _) = div_by_reciprocal_u64(rem, cur, d_norm, reciprocal);
        out[0] = q0;
        return;
    }
    let inv = 64 - shift;
    let mut rem = if cur < d {
        out[i] = 0;
        let next = x_slice[i - 1];
        let r = (cur << shift) | (next >> inv);
        cur = next;
        i -= 1;
        r
    } else {
        cur >> inv
    };
    while i > 0 {
        let next = x_slice[i - 1];
        let (q, next_rem) =
            div_by_reciprocal_u64(rem, (cur << shift) | (next >> inv), d_norm, reciprocal);
        out[i] = q;
        rem = next_rem;
        cur = next;
        i -= 1;
    }
    let (q0, _) = div_by_reciprocal_u64(rem, cur << shift, d_norm, reciprocal);
    out[0] = q0;
}

#[inline(never)]
fn div_by_u64(
    scratch: &mut DivisionScratch,
    q_sign: Sign,
    x_slice: &[u64],
    d: u64,
) -> Result<BigInt, BigIntOverflow> {
    let x_len = x_slice.len();
    let shift = d.leading_zeros();
    let d_norm = d << shift;
    let reciprocal = u64_reciprocal(scratch, d, d_norm);
    if x_len <= 6 {
        let mut q_buf = [0u64; 6];
        div_by_u64_into(x_slice, d, d_norm, shift, reciprocal, &mut q_buf[..x_len]);
        return bigint_from_stack_6(q_sign, q_buf, x_len);
    }
    ensure_len(&mut scratch.quotient, x_len);
    div_by_u64_into(
        x_slice,
        d,
        d_norm,
        shift,
        reciprocal,
        &mut scratch.quotient[..x_len],
    );
    BigInt::try_from_u64_slice(q_sign, &scratch.quotient[..x_len])
}

#[inline(never)]
fn div_by_pow2_u64(x_slice: &[u64], shift: u32, q_sign: Sign) -> Result<BigInt, BigIntOverflow> {
    let x_len = x_slice.len();
    let inv = 64 - shift;
    let out_len = x_len - usize::from((x_slice[x_len - 1] >> shift) == 0);
    if out_len == 1 {
        let word = (x_slice[0] >> shift) | (x_slice[1] << inv);
        return Ok(from_u64_word(q_sign, word));
    }
    if out_len <= 6 {
        let mut buf = [0u64; 6];
        for i in 0..x_len - 1 {
            buf[i] = (x_slice[i] >> shift) | (x_slice[i + 1] << inv);
        }
        if out_len == x_len {
            buf[x_len - 1] = x_slice[x_len - 1] >> shift;
        }
        return bigint_from_stack_6(q_sign, buf, out_len);
    }
    let mut out = try_vec_with_capacity(out_len)?;
    for i in 0..x_len - 1 {
        out.push((x_slice[i] >> shift) | (x_slice[i + 1] << inv));
    }
    if out_len == x_len {
        out.push(x_slice[x_len - 1] >> shift);
    }
    Ok(BigInt::from_biguint(q_sign, BigUint::from_u64_vec(out)))
}

pub(crate) fn try_mul_mod_fast(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    modulus: &BigInt,
    m_id: u32,
    gc_count: u64,
    same: bool,
) -> Result<Option<BigInt>, BigIntOverflow> {
    if modulus.magnitude().to_u64() == Some(1) {
        return Ok(Some(BigInt::ZERO));
    }
    let Some(m_slice) = modulus.magnitude().multi_limbs() else {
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

fn reduce_small_product(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    prod: &[u64],
    divisor: Divisor<'_>,
) -> Result<BigInt, BigIntOverflow> {
    let m_slice = divisor.limbs;
    match cmp_slices(prod, m_slice) {
        Ordering::Less => return BigInt::try_from_u64_slice(prod_sign, prod),
        Ordering::Equal => return Ok(BigInt::ZERO),
        Ordering::Greater => {}
    }
    let n = m_slice.len();
    if (2..=10).contains(&n) {
        let top = m_slice[n - 1];
        if top & top.wrapping_add(1) == 0
            && (n == 2 || m_slice[n - 2] == u64::MAX)
            && let Some(rem) = crate::builtins::bigint_mod::rem_slices(prod_sign, prod, m_slice)?
        {
            return Ok(rem);
        }
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(rem) =
        try_rem_barrett_cached(scratch, prod_sign, prod, n, divisor.id, divisor.gc_count)?
    {
        return Ok(rem);
    }
    let res = rem_long(scratch, prod_sign, prod, divisor)?;
    scratch.release_large_buffers();
    Ok(res)
}

#[inline(never)]
fn mul_mod_4x4(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    x_slice: &[u64],
    y_slice: &[u64],
    divisor: Divisor<'_>,
    same: bool,
) -> Result<BigInt, BigIntOverflow> {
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
) -> Result<BigInt, BigIntOverflow> {
    let a = [
        x_slice[0], x_slice[1], x_slice[2], x_slice[3], x_slice[4], x_slice[5],
    ];
    let b = [
        y_slice[0], y_slice[1], y_slice[2], y_slice[3], y_slice[4], y_slice[5],
    ];
    let buf = crate::bigint::small::mul_6x6(a, b);
    reduce_small_product(scratch, prod_sign, trim_slice(&buf), divisor)
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn mul_mod_8x8(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    x_slice: &[u64],
    y_slice: &[u64],
    divisor: Divisor<'_>,
    same: bool,
) -> Result<BigInt, BigIntOverflow> {
    let a = [
        x_slice[0], x_slice[1], x_slice[2], x_slice[3], x_slice[4], x_slice[5], x_slice[6],
        x_slice[7],
    ];
    let buf = if same {
        crate::bigint::wide::sqr_8(a)
    } else {
        let b = [
            y_slice[0], y_slice[1], y_slice[2], y_slice[3], y_slice[4], y_slice[5], y_slice[6],
            y_slice[7],
        ];
        crate::bigint::wide::mul_8x8(a, b)
    };
    reduce_small_product(scratch, prod_sign, trim_slice(&buf), divisor)
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn mul_mod_9x9(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    x_slice: &[u64],
    y_slice: &[u64],
    divisor: Divisor<'_>,
    same: bool,
) -> Result<BigInt, BigIntOverflow> {
    let a = [
        x_slice[0], x_slice[1], x_slice[2], x_slice[3], x_slice[4], x_slice[5], x_slice[6],
        x_slice[7], x_slice[8],
    ];
    let mut buf = [0u64; 18];
    if same {
        crate::bigint::wide::sqr_9_into(&a, &mut buf);
    } else {
        let b = [
            y_slice[0], y_slice[1], y_slice[2], y_slice[3], y_slice[4], y_slice[5], y_slice[6],
            y_slice[7], y_slice[8],
        ];
        crate::bigint::wide::mul_9x9_into(&a, &b, &mut buf);
    }
    reduce_small_product(scratch, prod_sign, trim_slice(&buf), divisor)
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn mul_mod_16x16(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    x_slice: &[u64],
    y_slice: &[u64],
    divisor: Divisor<'_>,
    same: bool,
) -> Result<BigInt, BigIntOverflow> {
    let mut a = [0u64; 16];
    a[..x_slice.len()].copy_from_slice(x_slice);
    let mut buf = [0u64; 32];
    if same {
        crate::bigint::wide::sqr_16_into(&a, &mut buf);
    } else {
        let mut b = [0u64; 16];
        b[..y_slice.len()].copy_from_slice(y_slice);
        crate::bigint::wide::mul_16x16_into(&a, &b, &mut buf);
    }
    reduce_small_product(scratch, prod_sign, trim_slice(&buf), divisor)
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn mul_mod_32x32(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    x_slice: &[u64],
    y_slice: &[u64],
    divisor: Divisor<'_>,
    same: bool,
) -> Result<BigInt, BigIntOverflow> {
    let mut a = [0u64; 32];
    a[..x_slice.len()].copy_from_slice(x_slice);
    let mut buf = [0u64; 64];
    if same {
        crate::bigint::wide::sqr_32_into(&a, &mut buf);
    } else {
        let mut b = [0u64; 32];
        b[..y_slice.len()].copy_from_slice(y_slice);
        crate::bigint::wide::mul_32x32_into(&a, &b, &mut buf);
    }
    reduce_small_product(scratch, prod_sign, trim_slice(&buf), divisor)
}

fn mul_mod_slices(
    scratch: &mut DivisionScratch,
    prod_sign: Sign,
    x_slice: &[u64],
    y_slice: &[u64],
    divisor: Divisor<'_>,
    same: bool,
) -> Result<Option<BigInt>, BigIntOverflow> {
    if x_slice.len() == 4 && y_slice.len() == 4 {
        return mul_mod_4x4(scratch, prod_sign, x_slice, y_slice, divisor, same).map(Some);
    }
    #[cfg(target_arch = "x86_64")]
    if x_slice.len() == 6 && y_slice.len() == 6 && same {
        let buf = crate::bigint::wide::sqr_6([
            x_slice[0], x_slice[1], x_slice[2], x_slice[3], x_slice[4], x_slice[5],
        ]);
        return reduce_small_product(scratch, prod_sign, trim_slice(&buf), divisor).map(Some);
    }
    if x_slice.len() == 6 && y_slice.len() == 6 && !same {
        return mul_mod_6x6(scratch, prod_sign, x_slice, y_slice, divisor).map(Some);
    }
    #[cfg(target_arch = "x86_64")]
    if x_slice.len() == 8 && y_slice.len() == 8 {
        return mul_mod_8x8(scratch, prod_sign, x_slice, y_slice, divisor, same).map(Some);
    }
    #[cfg(target_arch = "x86_64")]
    if x_slice.len() == 9 && y_slice.len() == 9 {
        return mul_mod_9x9(scratch, prod_sign, x_slice, y_slice, divisor, same).map(Some);
    }
    #[cfg(target_arch = "x86_64")]
    if same && (13..=16).contains(&x_slice.len()) {
        return mul_mod_16x16(scratch, prod_sign, x_slice, y_slice, divisor, true).map(Some);
    }
    #[cfg(target_arch = "x86_64")]
    if !same {
        let min = x_slice.len().min(y_slice.len());
        let max = x_slice.len().max(y_slice.len());
        if min >= 13 && max <= 16 {
            return mul_mod_16x16(scratch, prod_sign, x_slice, y_slice, divisor, false).map(Some);
        }
    }
    #[cfg(target_arch = "x86_64")]
    if same && (22..=32).contains(&x_slice.len()) {
        return mul_mod_32x32(scratch, prod_sign, x_slice, y_slice, divisor, true).map(Some);
    }
    #[cfg(target_arch = "x86_64")]
    if !same {
        let min = x_slice.len().min(y_slice.len());
        let max = x_slice.len().max(y_slice.len());
        if min >= 22 && max <= 32 {
            return mul_mod_32x32(scratch, prod_sign, x_slice, y_slice, divisor, false).map(Some);
        }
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
        Ordering::Less => return Ok(Some(BigInt::try_from_u64_slice(prod_sign, prod)?)),
        Ordering::Equal => return Ok(Some(BigInt::ZERO)),
        Ordering::Greater => {}
    }
    let n = m_slice.len();
    if (2..=10).contains(&n) {
        let top = m_slice[n - 1];
        if top & top.wrapping_add(1) == 0
            && (n == 2 || m_slice[n - 2] == u64::MAX)
            && let Some(rem) = crate::builtins::bigint_mod::rem_slices(prod_sign, prod, m_slice)?
        {
            return Ok(Some(rem));
        }
    }
    let res = rem_long_product(scratch, prod_sign, prod_len, divisor)?;
    scratch.release_large_buffers();
    Ok(Some(res))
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
        #[cfg(target_arch = "x86_64")]
        {
            scratch.divisor_hits = scratch.divisor_hits.saturating_add(1);
        }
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
        #[cfg(target_arch = "x86_64")]
        {
            scratch.divisor_hits = scratch.divisor_hits.saturating_add(1);
        }
        return Ok(());
    }
    #[cfg(target_arch = "x86_64")]
    {
        scratch.barrett_mu.clear();
        scratch.divisor_hits = 1;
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

// Caches floor(B^(2n)/M) after the second hit so single-use divisors pay no setup
// while repeated modPow and field moduli switch to half-multiply Barrett reduction.
#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
fn prepare_barrett_mu(scratch: &mut DivisionScratch) {
    let n = scratch.divisor_raw.len();
    if !(2..=MAX_DIVISOR_LIMBS).contains(&n) {
        return;
    }
    if scratch.divisor_raw[n - 1] == 1 && scratch.divisor_raw[..n - 1].iter().all(|&w| w == 0) {
        return;
    }
    let div_len = 2 * n + 1;
    ensure_len(&mut scratch.dividend, div_len);
    for slot in &mut scratch.dividend[..2 * n] {
        *slot = !0u64;
    }
    scratch.dividend[2 * n] = !(1u64 << scratch.divisor_shift);
    scratch.barrett_mu.clear();
    scratch.barrett_mu.resize(n + 1, 0);
    let reciprocal = scratch.divisor_reciprocal;
    let DivisionScratch {
        dividend,
        divisor,
        barrett_mu,
        ..
    } = scratch;
    let dividend = &mut dividend[..div_len];
    let divisor = &divisor[..n];
    let mu = &mut barrett_mu[..=n];
    let d_top = divisor[n - 1];
    let d_next = divisor[n - 2];
    for j in (0..=n).rev() {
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
        mu[j] = q;
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn rem_barrett_into(
    x_sign: Sign,
    x_slice: &[u64],
    modulus: &[u64],
    mu: &[u64],
    q_buf: &mut [u64],
    r_buf: &mut [u64],
) -> Result<BigInt, BigIntOverflow> {
    let n = modulus.len();
    let q1 = &x_slice[n - 1..];
    let k = q1.len();
    crate::bigint::wide::barrett_upper_half(q1, mu, n, &mut q_buf[..k + 2]);
    let q3 = trim_slice(&q_buf[2..k + 2]);
    crate::bigint::wide::barrett_lower_half(q3, modulus, &mut r_buf[..n + 1]);
    let mut borrow = false;
    for (i, slot) in r_buf[..n + 1].iter_mut().enumerate() {
        let xi = x_slice.get(i).copied().unwrap_or(0);
        let (d1, b1) = xi.overflowing_sub(*slot);
        let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
        *slot = d2;
        borrow = b1 || b2;
    }
    while r_buf[n] != 0 || cmp_slices(&r_buf[..n], modulus) != Ordering::Less {
        let mut sub_borrow = false;
        for (slot, &m) in r_buf[..n].iter_mut().zip(modulus) {
            let (d1, b1) = slot.overflowing_sub(m);
            let (d2, b2) = d1.overflowing_sub(u64::from(sub_borrow));
            *slot = d2;
            sub_borrow = b1 || b2;
        }
        r_buf[n] = r_buf[n].wrapping_sub(u64::from(sub_borrow));
    }
    BigInt::try_from_u64_slice(x_sign, &r_buf[..n])
}

// Dispatches cached x86-64 Barrett moduli directly from div_or_rem_fast and
// reduce_small_product, skipping rem_long, rem_barrett_slices, and buffer release.
#[cfg(target_arch = "x86_64")]
#[inline]
fn try_rem_barrett_cached(
    scratch: &DivisionScratch,
    x_sign: Sign,
    x_slice: &[u64],
    divisor_len: usize,
    y_id: u32,
    gc_count: u64,
) -> Result<Option<BigInt>, BigIntOverflow> {
    if y_id == 0
        || scratch.divisor_id != y_id
        || scratch.divisor_gc != gc_count
        || scratch.barrett_mu.len() != divisor_len + 1
        || x_slice.len() > 2 * divisor_len
    {
        return Ok(None);
    }
    match divisor_len {
        6 => {
            let m: &[u64; 6] = scratch.divisor_raw[..6].try_into().unwrap();
            let mu: &[u64; 7] = scratch.barrett_mu[..7].try_into().unwrap();
            let rem = crate::bigint::wide::barrett_reduce_6(x_slice, m, mu);
            Ok(Some(BigInt::from_inline_limbs(x_sign, rem)))
        }
        8 => {
            let m: &[u64; 8] = scratch.divisor_raw[..8].try_into().unwrap();
            let mu: &[u64; 9] = scratch.barrett_mu[..9].try_into().unwrap();
            let rem = crate::bigint::wide::barrett_reduce_8(x_slice, m, mu);
            Ok(Some(BigInt::try_from_u64_slice(x_sign, &rem)?))
        }
        9 => {
            let m: &[u64; 9] = scratch.divisor_raw[..9].try_into().unwrap();
            let mu: &[u64; 10] = scratch.barrett_mu[..10].try_into().unwrap();
            let rem = crate::bigint::wide::barrett_reduce_9(x_slice, m, mu);
            Ok(Some(BigInt::try_from_u64_slice(x_sign, &rem)?))
        }
        32 => {
            let m: &[u64; 32] = scratch.divisor_raw[..32].try_into().unwrap();
            let mu: &[u64; 33] = scratch.barrett_mu[..33].try_into().unwrap();
            let rem = crate::bigint::wide::barrett_reduce_32(x_slice, m, mu);
            Ok(Some(BigInt::try_from_u64_slice(x_sign, &rem)?))
        }
        _ => Ok(None),
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn rem_barrett_slices(
    scratch: &mut DivisionScratch,
    x_sign: Sign,
    x_slice: &[u64],
    n: usize,
) -> Result<BigInt, BigIntOverflow> {
    if n == 6 {
        let m: &[u64; 6] = scratch.divisor_raw[..6].try_into().unwrap();
        let mu: &[u64; 7] = scratch.barrett_mu[..7].try_into().unwrap();
        let rem = crate::bigint::wide::barrett_reduce_6(x_slice, m, mu);
        return Ok(BigInt::from_inline_limbs(x_sign, rem));
    }
    if n == 8 {
        let m: &[u64; 8] = scratch.divisor_raw[..8].try_into().unwrap();
        let mu: &[u64; 9] = scratch.barrett_mu[..9].try_into().unwrap();
        let rem = crate::bigint::wide::barrett_reduce_8(x_slice, m, mu);
        return BigInt::try_from_u64_slice(x_sign, &rem);
    }
    if n == 9 {
        let m: &[u64; 9] = scratch.divisor_raw[..9].try_into().unwrap();
        let mu: &[u64; 10] = scratch.barrett_mu[..10].try_into().unwrap();
        let rem = crate::bigint::wide::barrett_reduce_9(x_slice, m, mu);
        return BigInt::try_from_u64_slice(x_sign, &rem);
    }
    if n == 32 {
        let m: &[u64; 32] = scratch.divisor_raw[..32].try_into().unwrap();
        let mu: &[u64; 33] = scratch.barrett_mu[..33].try_into().unwrap();
        let rem = crate::bigint::wide::barrett_reduce_32(x_slice, m, mu);
        return BigInt::try_from_u64_slice(x_sign, &rem);
    }
    let k = x_slice.len() - (n - 1);
    ensure_len(&mut scratch.dividend, k + 2);
    ensure_len(&mut scratch.quotient, n + 1);
    let DivisionScratch {
        divisor_raw,
        barrett_mu,
        dividend,
        quotient,
        ..
    } = scratch;
    rem_barrett_into(
        x_sign,
        x_slice,
        &divisor_raw[..n],
        &barrett_mu[..n + 1],
        &mut dividend[..k + 2],
        &mut quotient[..n + 1],
    )
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn rem_barrett_product(
    scratch: &mut DivisionScratch,
    x_sign: Sign,
    x_len: usize,
    n: usize,
) -> Result<BigInt, BigIntOverflow> {
    if n == 6 {
        let DivisionScratch {
            product,
            divisor_raw,
            barrett_mu,
            ..
        } = scratch;
        let m: &[u64; 6] = divisor_raw[..6].try_into().unwrap();
        let mu: &[u64; 7] = barrett_mu[..7].try_into().unwrap();
        let rem = crate::bigint::wide::barrett_reduce_6(&product[..x_len], m, mu);
        return Ok(BigInt::from_inline_limbs(x_sign, rem));
    }
    if n == 8 {
        let DivisionScratch {
            product,
            divisor_raw,
            barrett_mu,
            ..
        } = scratch;
        let m: &[u64; 8] = divisor_raw[..8].try_into().unwrap();
        let mu: &[u64; 9] = barrett_mu[..9].try_into().unwrap();
        let rem = crate::bigint::wide::barrett_reduce_8(&product[..x_len], m, mu);
        return BigInt::try_from_u64_slice(x_sign, &rem);
    }
    if n == 9 {
        let DivisionScratch {
            product,
            divisor_raw,
            barrett_mu,
            ..
        } = scratch;
        let m: &[u64; 9] = divisor_raw[..9].try_into().unwrap();
        let mu: &[u64; 10] = barrett_mu[..10].try_into().unwrap();
        let rem = crate::bigint::wide::barrett_reduce_9(&product[..x_len], m, mu);
        return BigInt::try_from_u64_slice(x_sign, &rem);
    }
    if n == 32 {
        let DivisionScratch {
            product,
            divisor_raw,
            barrett_mu,
            ..
        } = scratch;
        let m: &[u64; 32] = divisor_raw[..32].try_into().unwrap();
        let mu: &[u64; 33] = barrett_mu[..33].try_into().unwrap();
        let rem = crate::bigint::wide::barrett_reduce_32(&product[..x_len], m, mu);
        return BigInt::try_from_u64_slice(x_sign, &rem);
    }
    let k = x_len - (n - 1);
    ensure_len(&mut scratch.dividend, k + 2);
    ensure_len(&mut scratch.quotient, n + 1);
    let DivisionScratch {
        product,
        divisor_raw,
        barrett_mu,
        dividend,
        quotient,
        ..
    } = scratch;
    rem_barrett_into(
        x_sign,
        &product[..x_len],
        &divisor_raw[..n],
        &barrett_mu[..n + 1],
        &mut dividend[..k + 2],
        &mut quotient[..n + 1],
    )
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

#[cfg(any(not(target_arch = "x86_64"), test))]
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
#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(always)]
fn refine_quotient_portable(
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

#[cfg(not(target_arch = "x86_64"))]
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
    refine_quotient_portable(u1, u0, rem, w2_idx, d_top, d_next, reciprocal)
}

#[cfg(target_arch = "x86_64")]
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
    crate::bigint::wide::refine_quotient(u1, u0, rem, w2_idx, d_top, d_next, reciprocal)
}

/// Accumulates `lower[i] + divisor[i] * q + borrow` in 32-bit halves so every intermediate sum
/// stays within `u64::MAX`, eliminating dual `overflowing_add` carry checks and register spills.
#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(never)]
fn sub_mul_inverted_portable(lower: &mut [u64], divisor: &[u64], q: u64) -> u64 {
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

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn sub_mul_inverted(lower: &mut [u64], divisor: &[u64], q: u64) -> u64 {
    sub_mul_inverted_portable(lower, divisor, q)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn sub_mul_inverted(lower: &mut [u64], divisor: &[u64], q: u64) -> u64 {
    crate::bigint::wide::sub_mul_inverted(lower, divisor, q)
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

fn finish_rem(
    dividend: &mut [u64],
    n: usize,
    shift: u32,
    x_sign: Sign,
) -> Result<BigInt, BigIntOverflow> {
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
    BigInt::try_from_u64_slice(x_sign, rem)
}

#[inline(never)]
fn rem_long(
    scratch: &mut DivisionScratch,
    x_sign: Sign,
    x_slice: &[u64],
    divisor: Divisor<'_>,
) -> Result<BigInt, BigIntOverflow> {
    let n = divisor.limbs.len();
    let x_len = x_slice.len();
    prepare_divisor(scratch, divisor)?;
    #[cfg(target_arch = "x86_64")]
    if (n..=2 * n).contains(&x_len) {
        if scratch.barrett_mu.len() != n + 1 && scratch.divisor_hits >= 2 {
            prepare_barrett_mu(scratch);
        }
        if scratch.barrett_mu.len() == n + 1 {
            return rem_barrett_slices(scratch, x_sign, x_slice, n);
        }
    }
    let shift = scratch.divisor_shift;
    let reciprocal = scratch.divisor_reciprocal;
    ensure_len(&mut scratch.dividend, x_len + 1);
    load_dividend_inverted(x_slice, shift, &mut scratch.dividend[..x_len + 1]);
    rem_reduce(
        &mut scratch.dividend[..x_len + 1],
        &scratch.divisor[..n],
        reciprocal,
    );
    finish_rem(&mut scratch.dividend[..x_len + 1], n, shift, x_sign)
}

#[inline(never)]
fn rem_long_product(
    scratch: &mut DivisionScratch,
    x_sign: Sign,
    x_len: usize,
    divisor: Divisor<'_>,
) -> Result<BigInt, BigIntOverflow> {
    let n = divisor.limbs.len();
    prepare_divisor(scratch, divisor)?;
    #[cfg(target_arch = "x86_64")]
    if (n..=2 * n).contains(&x_len) {
        if scratch.barrett_mu.len() != n + 1 && scratch.divisor_hits >= 2 {
            prepare_barrett_mu(scratch);
        }
        if scratch.barrett_mu.len() == n + 1 {
            return rem_barrett_product(scratch, x_sign, x_len, n);
        }
    }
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
    finish_rem(&mut scratch.dividend[..x_len + 1], n, shift, x_sign)
}

#[inline(never)]
fn div_long(
    scratch: &mut DivisionScratch,
    q_sign: Sign,
    x_slice: &[u64],
    divisor: Divisor<'_>,
) -> Result<BigInt, BigIntOverflow> {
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
    BigInt::try_from_u64_slice(q_sign, &quotient[..=m])
}

#[cfg(test)]
#[path = "bigint_div_tests.rs"]
mod tests;
