// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Infallible <=6-limb BigInt arithmetic and comparisons on stack buffers.
//! Avoids temporary Vec allocations and shrink reallocations on hot VM paths.

use core::cmp::Ordering;

use super::arith::{mul_wide, mul_wide_split};
use super::{BigInt, BigUint, INLINE_LIMBS, Limbs, Sign};

#[inline(always)]
fn inline_parts(mag: &BigUint) -> Option<(&[u64; INLINE_LIMBS], usize)> {
    match &mag.limbs {
        Limbs::Inline { limbs, len } => Some((limbs, usize::from(*len))),
        Limbs::Heap(_) => None,
    }
}

#[inline(always)]
fn negate_sign(sign: Sign) -> Sign {
    match sign {
        Sign::Plus => Sign::Minus,
        Sign::Minus => Sign::Plus,
        Sign::Zero => Sign::Zero,
    }
}

#[inline(always)]
fn mac(acc: u64, a_lo: u64, a_hi: u64, b: u64, carry: u64) -> (u64, u64) {
    let (p_hi, p_lo) = mul_wide_split(b, a_lo, a_hi);
    let (s1, c1) = p_lo.overflowing_add(acc);
    let (s2, c2) = s1.overflowing_add(carry);
    (s2, p_hi + u64::from(c1) + u64::from(c2))
}

#[inline(always)]
fn add_4(a: [u64; 4], b: [u64; 4]) -> [u64; 5] {
    let (s0, c0) = a[0].overflowing_add(b[0]);
    let (s1, c1a) = a[1].overflowing_add(b[1]);
    let (s1, c1b) = s1.overflowing_add(u64::from(c0));
    let (s2, c2a) = a[2].overflowing_add(b[2]);
    let (s2, c2b) = s2.overflowing_add(u64::from(c1a || c1b));
    let (s3, c3a) = a[3].overflowing_add(b[3]);
    let (s3, c3b) = s3.overflowing_add(u64::from(c2a || c2b));
    let r4 = u64::from(c3a || c3b);
    [s0, s1, s2, s3, r4]
}

#[inline(always)]
fn sub_4(hi: [u64; 4], lo: [u64; 4]) -> [u64; 4] {
    let (d0, b0) = hi[0].overflowing_sub(lo[0]);
    let (d1, b1a) = hi[1].overflowing_sub(lo[1]);
    let (d1, b1b) = d1.overflowing_sub(u64::from(b0));
    let (d2, b2a) = hi[2].overflowing_sub(lo[2]);
    let (d2, b2b) = d2.overflowing_sub(u64::from(b1a || b1b));
    let (d3, _b3a) = hi[3].overflowing_sub(lo[3]);
    let (d3, _b3b) = d3.overflowing_sub(u64::from(b2a || b2b));
    [d0, d1, d2, d3]
}

#[inline(always)]
fn cmp_4(a: &[u64; 4], b: &[u64; 4]) -> Ordering {
    (a[3], a[2], a[1], a[0]).cmp(&(b[3], b[2], b[1], b[0]))
}

#[inline(always)]
fn add_6(a: &[u64; 6], b: &[u64; 6]) -> [u64; 7] {
    let (s0, c0) = a[0].overflowing_add(b[0]);
    let (s1, c1a) = a[1].overflowing_add(b[1]);
    let (s1, c1b) = s1.overflowing_add(u64::from(c0));
    let (s2, c2a) = a[2].overflowing_add(b[2]);
    let (s2, c2b) = s2.overflowing_add(u64::from(c1a || c1b));
    let (s3, c3a) = a[3].overflowing_add(b[3]);
    let (s3, c3b) = s3.overflowing_add(u64::from(c2a || c2b));
    let (s4, c4a) = a[4].overflowing_add(b[4]);
    let (s4, c4b) = s4.overflowing_add(u64::from(c3a || c3b));
    let (s5, c5a) = a[5].overflowing_add(b[5]);
    let (s5, c5b) = s5.overflowing_add(u64::from(c4a || c4b));
    let r6 = u64::from(c5a || c5b);
    [s0, s1, s2, s3, s4, s5, r6]
}

#[inline(always)]
fn sub_6(hi: &[u64; 6], lo: &[u64; 6]) -> [u64; 6] {
    let (d0, b0) = hi[0].overflowing_sub(lo[0]);
    let (d1, b1a) = hi[1].overflowing_sub(lo[1]);
    let (d1, b1b) = d1.overflowing_sub(u64::from(b0));
    let (d2, b2a) = hi[2].overflowing_sub(lo[2]);
    let (d2, b2b) = d2.overflowing_sub(u64::from(b1a || b1b));
    let (d3, b3a) = hi[3].overflowing_sub(lo[3]);
    let (d3, b3b) = d3.overflowing_sub(u64::from(b2a || b2b));
    let (d4, b4a) = hi[4].overflowing_sub(lo[4]);
    let (d4, b4b) = d4.overflowing_sub(u64::from(b3a || b3b));
    let (d5, _) = hi[5].overflowing_sub(lo[5]);
    let (d5, _) = d5.overflowing_sub(u64::from(b4a || b4b));
    [d0, d1, d2, d3, d4, d5]
}

#[inline(always)]
fn cmp_6(a: &[u64; 6], b: &[u64; 6]) -> Ordering {
    (a[5], a[4], a[3], a[2], a[1], a[0]).cmp(&(b[5], b[4], b[3], b[2], b[1], b[0]))
}

pub(crate) fn cmp_slices(a: &[u64], b: &[u64]) -> Ordering {
    match a.len().cmp(&b.len()) {
        Ordering::Equal => a.iter().rev().cmp(b.iter().rev()),
        order => order,
    }
}

fn combine_small_into(
    a_sign: Sign,
    a_mag: &BigUint,
    b_sign: Sign,
    b_mag: &BigUint,
    out: &mut [u64; 7],
) -> Option<(Sign, usize)> {
    let (a_arr, a_len) = inline_parts(a_mag)?;
    let (b_arr, b_len) = inline_parts(b_mag)?;
    if a_sign == Sign::Zero {
        out[..INLINE_LIMBS].copy_from_slice(b_arr);
        return Some((b_sign, b_len));
    }
    if b_sign == Sign::Zero {
        out[..INLINE_LIMBS].copy_from_slice(a_arr);
        return Some((a_sign, a_len));
    }
    if a_len <= 1 && b_len <= 1 {
        let (a, b) = (a_arr[0], b_arr[0]);
        if a_sign == b_sign {
            let (lo, carry) = a.overflowing_add(b);
            out[0] = lo;
            out[1] = u64::from(carry);
            return Some((a_sign, 1 + usize::from(carry)));
        }
        return Some(match a.cmp(&b) {
            Ordering::Equal => (Sign::Zero, 0),
            Ordering::Greater => {
                out[0] = a - b;
                (a_sign, 1)
            }
            Ordering::Less => {
                out[0] = b - a;
                (b_sign, 1)
            }
        });
    }
    if a_len <= 4 && b_len <= 4 {
        let a = [a_arr[0], a_arr[1], a_arr[2], a_arr[3]];
        let b = [b_arr[0], b_arr[1], b_arr[2], b_arr[3]];
        if a_sign == b_sign {
            let sum = add_4(a, b);
            out[..5].copy_from_slice(&sum);
            return Some((a_sign, a_len.max(b_len) + 1));
        }
        return Some(match cmp_4(&a, &b) {
            Ordering::Equal => (Sign::Zero, 0),
            Ordering::Greater => {
                let diff = sub_4(a, b);
                out[..4].copy_from_slice(&diff);
                (a_sign, a_len)
            }
            Ordering::Less => {
                let diff = sub_4(b, a);
                out[..4].copy_from_slice(&diff);
                (b_sign, b_len)
            }
        });
    }
    if a_sign == b_sign {
        *out = add_6(a_arr, b_arr);
        return Some((a_sign, a_len.max(b_len) + 1));
    }
    Some(match cmp_6(a_arr, b_arr) {
        Ordering::Equal => (Sign::Zero, 0),
        Ordering::Greater => {
            out[..6].copy_from_slice(&sub_6(a_arr, b_arr));
            (a_sign, a_len)
        }
        Ordering::Less => {
            out[..6].copy_from_slice(&sub_6(b_arr, a_arr));
            (b_sign, b_len)
        }
    })
}

#[inline(always)]
fn mul_4x4(a: [u64; 4], b: [u64; 4]) -> [u64; 8] {
    let (a0_lo, a0_hi) = (a[0] & 0xffff_ffff, a[0] >> 32);
    let (c, r0) = mul_wide_split(b[0], a0_lo, a0_hi);
    let (r1, c) = mac(0, a0_lo, a0_hi, b[1], c);
    let (r2, c) = mac(0, a0_lo, a0_hi, b[2], c);
    let (r3, r4) = mac(0, a0_lo, a0_hi, b[3], c);
    let (a1_lo, a1_hi) = (a[1] & 0xffff_ffff, a[1] >> 32);
    let (r1, c) = mac(r1, a1_lo, a1_hi, b[0], 0);
    let (r2, c) = mac(r2, a1_lo, a1_hi, b[1], c);
    let (r3, c) = mac(r3, a1_lo, a1_hi, b[2], c);
    let (r4, r5) = mac(r4, a1_lo, a1_hi, b[3], c);
    let (a2_lo, a2_hi) = (a[2] & 0xffff_ffff, a[2] >> 32);
    let (r2, c) = mac(r2, a2_lo, a2_hi, b[0], 0);
    let (r3, c) = mac(r3, a2_lo, a2_hi, b[1], c);
    let (r4, c) = mac(r4, a2_lo, a2_hi, b[2], c);
    let (r5, r6) = mac(r5, a2_lo, a2_hi, b[3], c);
    let (a3_lo, a3_hi) = (a[3] & 0xffff_ffff, a[3] >> 32);
    let (r3, c) = mac(r3, a3_lo, a3_hi, b[0], 0);
    let (r4, c) = mac(r4, a3_lo, a3_hi, b[1], c);
    let (r5, c) = mac(r5, a3_lo, a3_hi, b[2], c);
    let (r6, r7) = mac(r6, a3_lo, a3_hi, b[3], c);
    [r0, r1, r2, r3, r4, r5, r6, r7]
}

#[inline(always)]
fn sqr_4(a: [u64; 4]) -> [u64; 8] {
    let (a0_lo, a0_hi) = (a[0] & 0xffff_ffff, a[0] >> 32);
    let (c, r1) = mul_wide_split(a[1], a0_lo, a0_hi);
    let (r2, c) = mac(0, a0_lo, a0_hi, a[2], c);
    let (r3, r4) = mac(0, a0_lo, a0_hi, a[3], c);
    let (a1_lo, a1_hi) = (a[1] & 0xffff_ffff, a[1] >> 32);
    let (r3, c) = mac(r3, a1_lo, a1_hi, a[2], 0);
    let (r4, r5) = mac(r4, a1_lo, a1_hi, a[3], c);
    let (a2_lo, a2_hi) = (a[2] & 0xffff_ffff, a[2] >> 32);
    let (r5, r6) = mac(r5, a2_lo, a2_hi, a[3], 0);
    let r7 = r6 >> 63;
    let r6 = (r6 << 1) | (r5 >> 63);
    let r5 = (r5 << 1) | (r4 >> 63);
    let r4 = (r4 << 1) | (r3 >> 63);
    let r3 = (r3 << 1) | (r2 >> 63);
    let r2 = (r2 << 1) | (r1 >> 63);
    let r1 = r1 << 1;
    let (p0_hi, r0) = mul_wide_split(a[0], a0_lo, a0_hi);
    let (r1, c) = r1.overflowing_add(p0_hi);
    let (p1_hi, p1_lo) = mul_wide_split(a[1], a1_lo, a1_hi);
    let (s, c1) = r2.overflowing_add(p1_lo);
    let (r2, c2) = s.overflowing_add(u64::from(c));
    let (s, c3) = r3.overflowing_add(p1_hi);
    let (r3, c4) = s.overflowing_add(u64::from(c1) + u64::from(c2));
    let c = u64::from(c3) + u64::from(c4);
    let (p2_hi, p2_lo) = mul_wide_split(a[2], a2_lo, a2_hi);
    let (s, c1) = r4.overflowing_add(p2_lo);
    let (r4, c2) = s.overflowing_add(c);
    let (s, c3) = r5.overflowing_add(p2_hi);
    let (r5, c4) = s.overflowing_add(u64::from(c1) + u64::from(c2));
    let c = u64::from(c3) + u64::from(c4);
    let (a3_lo, a3_hi) = (a[3] & 0xffff_ffff, a[3] >> 32);
    let (p3_hi, p3_lo) = mul_wide_split(a[3], a3_lo, a3_hi);
    let (s, c1) = r6.overflowing_add(p3_lo);
    let (r6, c2) = s.overflowing_add(c);
    let r7 = r7
        .wrapping_add(p3_hi)
        .wrapping_add(u64::from(c1) + u64::from(c2));
    [r0, r1, r2, r3, r4, r5, r6, r7]
}

fn mul_small_by_u64_into(
    limbs: &[u64; INLINE_LIMBS],
    len: usize,
    scalar: u64,
    out: &mut [u64; 12],
) -> usize {
    let (s_lo, s_hi) = (scalar & 0xffff_ffff, scalar >> 32);
    let mut carry = 0u64;
    if s_hi == 0 {
        for i in 0..len {
            let limb = limbs[i];
            let p0 = (limb & 0xffff_ffff) * s_lo;
            let p1 = (limb >> 32) * s_lo;
            let mid = (p0 >> 32) + (p1 & 0xffff_ffff);
            let prod_lo = (p0 & 0xffff_ffff) | (mid << 32);
            let prod_hi = (p1 >> 32) + (mid >> 32);
            let (lo, c) = prod_lo.overflowing_add(carry);
            out[i] = lo;
            carry = prod_hi + u64::from(c);
        }
    } else {
        for i in 0..len {
            let (prod_hi, prod_lo) = mul_wide_split(limbs[i], s_lo, s_hi);
            let (lo, c) = prod_lo.overflowing_add(carry);
            out[i] = lo;
            carry = prod_hi + u64::from(c);
        }
    }
    if carry != 0 {
        out[len] = carry;
        len + 1
    } else {
        len
    }
}

fn mul_small_slices(a: &[u64], b: &[u64], out: &mut [u64; 12]) -> usize {
    let b_len = b.len();
    for (i, &x) in a.iter().enumerate() {
        if x == 0 {
            if i == 0 {
                for slot in &mut out[..=b_len] {
                    *slot = 0;
                }
            } else {
                out[i + b_len] = 0;
            }
            continue;
        }
        let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
        let mut carry = 0u64;
        if i == 0 {
            for (j, &y) in b.iter().enumerate() {
                let (lo, hi) = mac(0, x_lo, x_hi, y, carry);
                out[j] = lo;
                carry = hi;
            }
            out[b_len] = carry;
        } else {
            for (j, &y) in b.iter().enumerate() {
                let (lo, hi) = mac(out[i + j], x_lo, x_hi, y, carry);
                out[i + j] = lo;
                carry = hi;
            }
            out[i + b_len] = carry;
        }
    }
    a.len() + b_len
}

fn sqr_small_slices(a: &[u64], out: &mut [u64; 12]) -> usize {
    let len = a.len();
    for slot in &mut out[..2 * len] {
        *slot = 0;
    }
    for i in 0..len.saturating_sub(1) {
        let x = a[i];
        if x == 0 {
            continue;
        }
        let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
        let mut carry = 0u64;
        for j in i + 1..len {
            let (p_hi, p_lo) = mul_wide_split(a[j], x_lo, x_hi);
            let (s1, c1) = p_lo.overflowing_add(out[i + j]);
            let (s2, c2) = s1.overflowing_add(carry);
            out[i + j] = s2;
            carry = p_hi + u64::from(c1) + u64::from(c2);
        }
        out[i + len] = carry;
    }
    let mut dbl_carry = 0u64;
    for slot in &mut out[1..2 * len] {
        let v = *slot;
        *slot = (v << 1) | dbl_carry;
        dbl_carry = v >> 63;
    }
    let mut carry = 0u64;
    for i in 0..len {
        let (p_hi, p_lo) = mul_wide(a[i], a[i]);
        let (s0, c0) = out[2 * i].overflowing_add(p_lo);
        let (s0b, c1) = s0.overflowing_add(carry);
        out[2 * i] = s0b;
        let (s1, c2) = out[2 * i + 1].overflowing_add(p_hi);
        let (s1b, c3) = s1.overflowing_add(u64::from(c0) + u64::from(c1));
        out[2 * i + 1] = s1b;
        carry = u64::from(c2) + u64::from(c3);
    }
    debug_assert_eq!(carry, 0);
    2 * len
}

fn cmp_mag(a: &BigUint, b: &BigUint) -> Ordering {
    cmp_slices(a.as_limbs(), b.as_limbs())
}

impl BigInt {
    #[inline(always)]
    pub(crate) fn is_inline(&self) -> bool {
        matches!(self.mag.limbs, Limbs::Inline { .. })
    }

    #[inline(always)]
    pub(crate) fn is_one(&self) -> bool {
        self.sign == Sign::Plus
            && matches!(&self.mag.limbs, Limbs::Inline { limbs, len: 1 } if limbs[0] == 1)
    }

    #[inline(always)]
    pub(crate) fn write_slice_into(slot: &mut Option<BigInt>, sign: Sign, limbs: &[u64]) -> usize {
        let mut len = limbs.len();
        while len > 0 && limbs[len - 1] == 0 {
            len -= 1;
        }
        if len == 0 || sign == Sign::Zero {
            *slot = Some(BigInt::ZERO);
            return 0;
        }
        let trimmed = &limbs[..len];
        if len <= INLINE_LIMBS {
            *slot = Some(BigInt {
                sign,
                mag: BigUint {
                    limbs: Limbs::from_trimmed_inline(trimmed),
                },
            });
            return 0;
        }
        *slot = Some(BigInt {
            sign,
            mag: BigUint {
                limbs: Limbs::Heap(Box::from(trimmed)),
            },
        });
        len * core::mem::size_of::<u64>()
    }

    #[inline(always)]
    pub(crate) fn write_u64_into(slot: &mut Option<BigInt>, sign: Sign, value: u64) -> usize {
        if value == 0 || sign == Sign::Zero {
            *slot = Some(BigInt::ZERO);
            return 0;
        }
        *slot = Some(BigInt {
            sign,
            mag: BigUint {
                limbs: Limbs::from_trimmed_inline(&[value]),
            },
        });
        0
    }

    pub(crate) fn try_add_small_into(
        &self,
        rhs: &BigInt,
        out: &mut [u64; 7],
    ) -> Option<(Sign, usize)> {
        combine_small_into(self.sign, &self.mag, rhs.sign, &rhs.mag, out)
    }

    pub(crate) fn try_sub_small_into(
        &self,
        rhs: &BigInt,
        out: &mut [u64; 7],
    ) -> Option<(Sign, usize)> {
        combine_small_into(self.sign, &self.mag, negate_sign(rhs.sign), &rhs.mag, out)
    }

    pub(crate) fn try_sub_i32_small_into(
        &self,
        step: i32,
        out: &mut [u64; 7],
    ) -> Option<(Sign, usize)> {
        if step == 0 {
            let (arr, len) = inline_parts(&self.mag)?;
            out[..len].copy_from_slice(&arr[..len]);
            return Some((self.sign, len));
        }
        let b_sign = if step > 0 { Sign::Minus } else { Sign::Plus };
        let b_mag = BigUint::from(u64::from(step.unsigned_abs()));
        combine_small_into(self.sign, &self.mag, b_sign, &b_mag, out)
    }

    pub(crate) fn mul_small_into(
        &self,
        rhs: &BigInt,
        out: &mut [u64; 12],
    ) -> Option<(Sign, usize)> {
        if self.is_zero() || rhs.is_zero() {
            return Some((Sign::Zero, 0));
        }
        let (a_arr, a_len) = inline_parts(&self.mag)?;
        let (b_arr, b_len) = inline_parts(&rhs.mag)?;
        let sign = if self.sign == rhs.sign {
            Sign::Plus
        } else {
            Sign::Minus
        };
        if a_len <= 1 && b_len <= 1 {
            let (hi, lo) = mul_wide(a_arr[0], b_arr[0]);
            out[0] = lo;
            out[1] = hi;
            return Some((sign, 1 + usize::from(hi != 0)));
        }
        if b_len == 1 {
            return Some((sign, mul_small_by_u64_into(a_arr, a_len, b_arr[0], out)));
        }
        if a_len == 1 {
            return Some((sign, mul_small_by_u64_into(b_arr, b_len, a_arr[0], out)));
        }
        if a_len == 4 && b_len == 4 {
            let a = [a_arr[0], a_arr[1], a_arr[2], a_arr[3]];
            let b = [b_arr[0], b_arr[1], b_arr[2], b_arr[3]];
            let buf = if core::ptr::eq(self, rhs) {
                sqr_4(a)
            } else {
                mul_4x4(a, b)
            };
            out[..8].copy_from_slice(&buf);
            return Some((sign, 8));
        }
        let len = if core::ptr::eq(self, rhs) {
            sqr_small_slices(&a_arr[..a_len], out)
        } else {
            mul_small_slices(&a_arr[..a_len], &b_arr[..b_len], out)
        };
        Some((sign, len))
    }

    #[cfg(test)]
    pub(crate) fn try_add_small(&self, rhs: &BigInt) -> Option<BigInt> {
        let mut buf = [0u64; 7];
        let (sign, len) = self.try_add_small_into(rhs, &mut buf)?;
        Some(BigInt::from_u64_slice(sign, &buf[..len]))
    }

    #[cfg(test)]
    pub(crate) fn try_sub_small(&self, rhs: &BigInt) -> Option<BigInt> {
        let mut buf = [0u64; 7];
        let (sign, len) = self.try_sub_small_into(rhs, &mut buf)?;
        Some(BigInt::from_u64_slice(sign, &buf[..len]))
    }

    #[cfg(test)]
    pub(crate) fn try_sub_i32_small(&self, step: i32) -> Option<BigInt> {
        if step == 0 {
            return Some(self.clone());
        }
        let mut buf = [0u64; 7];
        let (sign, len) = self.try_sub_i32_small_into(step, &mut buf)?;
        Some(BigInt::from_u64_slice(sign, &buf[..len]))
    }

    #[cfg(test)]
    pub(crate) fn try_mul_small(&self, rhs: &BigInt) -> Option<BigInt> {
        let mut buf = [0u64; 12];
        let (sign, len) = self.mul_small_into(rhs, &mut buf)?;
        Some(BigInt::from_u64_slice(sign, &buf[..len]))
    }

    pub(crate) fn cmp_fast(&self, other: &BigInt) -> Ordering {
        match self.sign.cmp(&other.sign) {
            Ordering::Equal => match self.sign {
                Sign::Minus => cmp_mag(&other.mag, &self.mag),
                _ => cmp_mag(&self.mag, &other.mag),
            },
            order => order,
        }
    }

    pub(crate) fn eq_fast(&self, other: &BigInt) -> bool {
        self.sign == other.sign && self.mag.as_limbs() == other.mag.as_limbs()
    }

    pub(crate) fn cmp_i32(&self, n: i32) -> Ordering {
        let n_sign = match n.cmp(&0) {
            Ordering::Less => Sign::Minus,
            Ordering::Equal => Sign::Zero,
            Ordering::Greater => Sign::Plus,
        };
        match self.sign.cmp(&n_sign) {
            Ordering::Equal => match self.sign {
                Sign::Zero => Ordering::Equal,
                Sign::Plus => match self.mag.to_u64() {
                    Some(mag) => mag.cmp(&(n as u64)),
                    None => Ordering::Greater,
                },
                Sign::Minus => match self.mag.to_u64() {
                    Some(mag) => u64::from(n.unsigned_abs()).cmp(&mag),
                    None => Ordering::Less,
                },
            },
            order => order,
        }
    }
}
