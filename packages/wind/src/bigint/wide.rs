// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Native x86-64 u128 kernels for 64-bit BigInt multiply, square, and division.
//! Hardware 64x64->128 mul replaces the 32-bit-half paths tuned for WebAssembly.

use alloc::vec::Vec;

#[inline(always)]
pub(crate) fn mul_wide(a: u64, b: u64) -> (u64, u64) {
    let prod = u128::from(a) * u128::from(b);
    ((prod >> 64) as u64, prod as u64)
}

#[inline(always)]
pub(crate) fn sqr_wide(x: u64) -> (u64, u64) {
    let prod = u128::from(x) * u128::from(x);
    ((prod >> 64) as u64, prod as u64)
}

#[inline(always)]
fn mul_first(digit: u64, x: u64, carry: u64) -> (u64, u64) {
    let sum = u128::from(digit) * u128::from(x) + u128::from(carry);
    (sum as u64, (sum >> 64) as u64)
}

// Adding acc before carry keeps the loop-carried dependency chain to one add+adc.
// Max value (2^64-1)^2 + 2*(2^64-1) equals u128::MAX, so neither add can overflow.
#[inline(always)]
fn mac(acc: u64, digit: u64, x: u64, carry: u64) -> (u64, u64) {
    let t = u128::from(digit) * u128::from(x) + u128::from(acc);
    let sum = t + u128::from(carry);
    (sum as u64, (sum >> 64) as u64)
}

pub(crate) fn mul_by_u64_push(limbs: &[u64], scalar: u64, out: &mut Vec<u64>) {
    let mut carry = 0u64;
    for &limb in limbs {
        let (lo, hi) = mul_first(limb, scalar, carry);
        out.push(lo);
        carry = hi;
    }
    if carry != 0 {
        out.push(carry);
    }
}

#[inline(always)]
pub(crate) fn mul_by_u64_into(limbs: &[u64], scalar: u64, out: &mut [u64]) -> u64 {
    let mut carry = 0u64;
    for (slot, &limb) in out.iter_mut().zip(limbs) {
        let (lo, hi) = mul_first(limb, scalar, carry);
        *slot = lo;
        carry = hi;
    }
    carry
}

pub(crate) fn mul_schoolbook_vec(outer: &[u64], inner: &[u64], out: &mut [u64]) {
    let x = outer[0];
    if x != 0 {
        let mut carry = 0u64;
        for (slot, &y) in out[..inner.len()].iter_mut().zip(inner) {
            let (lo, hi) = mul_first(y, x, carry);
            *slot = lo;
            carry = hi;
        }
        if let Some(slot) = out.get_mut(inner.len()) {
            *slot = carry;
        }
    }
    for (i, &x) in outer.iter().enumerate().skip(1) {
        if x == 0 {
            continue;
        }
        let (head, rest) = out.split_at_mut(i + inner.len());
        let mut carry = 0u64;
        for (slot, &y) in head[i..].iter_mut().zip(inner) {
            let (lo, hi) = mac(*slot, y, x, carry);
            *slot = lo;
            carry = hi;
        }
        if let Some(slot) = rest.first_mut() {
            *slot = carry;
        }
    }
}

pub(crate) fn mul_schoolbook_into(outer: &[u64], inner: &[u64], out: &mut [u64]) -> usize {
    if outer.is_empty() || inner.is_empty() {
        return 0;
    }
    let len = outer.len() + inner.len();
    let x = outer[0];
    if x != 0 {
        let mut carry = 0u64;
        for (slot, &y) in out[..inner.len()].iter_mut().zip(inner) {
            let (lo, hi) = mul_first(y, x, carry);
            *slot = lo;
            carry = hi;
        }
        out[inner.len()] = carry;
    } else {
        out[..=inner.len()].fill(0);
    }
    for (i, &x) in outer.iter().enumerate().skip(1) {
        if x == 0 {
            out[i + inner.len()] = 0;
            continue;
        }
        let (head, rest) = out.split_at_mut(i + inner.len());
        let mut carry = 0u64;
        for (slot, &y) in head[i..].iter_mut().zip(inner) {
            let (lo, hi) = mac(*slot, y, x, carry);
            *slot = lo;
            carry = hi;
        }
        rest[0] = carry;
    }
    len
}

pub(crate) fn sqr_schoolbook_into(a: &[u64], out: &mut [u64]) -> usize {
    let n = a.len();
    if n == 0 {
        return 0;
    }
    if n == 1 {
        let (hi, lo) = sqr_wide(a[0]);
        out[0] = lo;
        out[1] = hi;
        return 2;
    }
    let out = &mut out[..2 * n];
    out[0] = 0;
    out[2 * n - 1] = 0;
    let x0 = a[0];
    if x0 != 0 {
        let mut carry = 0u64;
        for (slot, &y) in out[1..n].iter_mut().zip(&a[1..]) {
            let (lo, hi) = mul_first(y, x0, carry);
            *slot = lo;
            carry = hi;
        }
        out[n] = carry;
    } else {
        out[1..=n].fill(0);
    }
    for i in 1..n - 1 {
        let x = a[i];
        if x == 0 {
            out[i + n] = 0;
            continue;
        }
        let (head, rest) = out.split_at_mut(i + n);
        let mut carry = 0u64;
        for (slot, &y) in head[2 * i + 1..].iter_mut().zip(&a[i + 1..]) {
            let (lo, hi) = mac(*slot, y, x, carry);
            *slot = lo;
            carry = hi;
        }
        rest[0] = carry;
    }
    let mut dbl_carry = 0u64;
    for slot in &mut out[1..] {
        let v = *slot;
        *slot = (v << 1) | dbl_carry;
        dbl_carry = v >> 63;
    }
    let mut carry = 0u128;
    for (pair, &x) in out.chunks_exact_mut(2).zip(a) {
        let prod = u128::from(x) * u128::from(x);
        let lo = u128::from(pair[0]) + u128::from(prod as u64) + carry;
        pair[0] = lo as u64;
        let hi = u128::from(pair[1]) + u128::from((prod >> 64) as u64) + (lo >> 64);
        pair[1] = hi as u64;
        carry = hi >> 64;
    }
    debug_assert_eq!(carry, 0);
    2 * n
}

#[inline(never)]
pub(crate) fn mul_4x4(a: [u64; 4], b: [u64; 4]) -> [u64; 8] {
    let (r0, c) = mul_first(b[0], a[0], 0);
    let (r1, c) = mul_first(b[1], a[0], c);
    let (r2, c) = mul_first(b[2], a[0], c);
    let (r3, r4) = mul_first(b[3], a[0], c);
    let (r1, c) = mac(r1, b[0], a[1], 0);
    let (r2, c) = mac(r2, b[1], a[1], c);
    let (r3, c) = mac(r3, b[2], a[1], c);
    let (r4, r5) = mac(r4, b[3], a[1], c);
    let (r2, c) = mac(r2, b[0], a[2], 0);
    let (r3, c) = mac(r3, b[1], a[2], c);
    let (r4, c) = mac(r4, b[2], a[2], c);
    let (r5, r6) = mac(r5, b[3], a[2], c);
    let (r3, c) = mac(r3, b[0], a[3], 0);
    let (r4, c) = mac(r4, b[1], a[3], c);
    let (r5, c) = mac(r5, b[2], a[3], c);
    let (r6, r7) = mac(r6, b[3], a[3], c);
    [r0, r1, r2, r3, r4, r5, r6, r7]
}

#[inline(never)]
pub(crate) fn sqr_4(a: [u64; 4]) -> [u64; 8] {
    let (r1, c) = mul_first(a[1], a[0], 0);
    let (r2, c) = mul_first(a[2], a[0], c);
    let (r3, r4) = mul_first(a[3], a[0], c);
    let (r3, c) = mac(r3, a[2], a[1], 0);
    let (r4, r5) = mac(r4, a[3], a[1], c);
    let (r5, r6) = mac(r5, a[3], a[2], 0);
    let r7 = r6 >> 63;
    let r6 = (r6 << 1) | (r5 >> 63);
    let r5 = (r5 << 1) | (r4 >> 63);
    let r4 = (r4 << 1) | (r3 >> 63);
    let r3 = (r3 << 1) | (r2 >> 63);
    let r2 = (r2 << 1) | (r1 >> 63);
    let r1 = r1 << 1;
    let (p0_hi, r0) = sqr_wide(a[0]);
    let s1 = u128::from(r1) + u128::from(p0_hi);
    let r1 = s1 as u64;
    let c = s1 >> 64;
    let (p1_hi, p1_lo) = sqr_wide(a[1]);
    let s2 = u128::from(r2) + u128::from(p1_lo) + c;
    let r2 = s2 as u64;
    let s3 = u128::from(r3) + u128::from(p1_hi) + (s2 >> 64);
    let r3 = s3 as u64;
    let c = s3 >> 64;
    let (p2_hi, p2_lo) = sqr_wide(a[2]);
    let s4 = u128::from(r4) + u128::from(p2_lo) + c;
    let r4 = s4 as u64;
    let s5 = u128::from(r5) + u128::from(p2_hi) + (s4 >> 64);
    let r5 = s5 as u64;
    let c = s5 >> 64;
    let (p3_hi, p3_lo) = sqr_wide(a[3]);
    let s6 = u128::from(r6) + u128::from(p3_lo) + c;
    let r6 = s6 as u64;
    let r7 = r7.wrapping_add(p3_hi).wrapping_add((s6 >> 64) as u64);
    [r0, r1, r2, r3, r4, r5, r6, r7]
}

#[inline(never)]
pub(crate) fn mul_6x6(a: [u64; 6], b: [u64; 6]) -> [u64; 12] {
    let (r0, c) = mul_first(b[0], a[0], 0);
    let (r1, c) = mul_first(b[1], a[0], c);
    let (r2, c) = mul_first(b[2], a[0], c);
    let (r3, c) = mul_first(b[3], a[0], c);
    let (r4, c) = mul_first(b[4], a[0], c);
    let (r5, r6) = mul_first(b[5], a[0], c);
    let mut out = [r0, r1, r2, r3, r4, r5, r6, 0, 0, 0, 0, 0];
    for i in 1..6 {
        let x = a[i];
        let (lo, c) = mac(out[i], b[0], x, 0);
        out[i] = lo;
        let (lo, c) = mac(out[i + 1], b[1], x, c);
        out[i + 1] = lo;
        let (lo, c) = mac(out[i + 2], b[2], x, c);
        out[i + 2] = lo;
        let (lo, c) = mac(out[i + 3], b[3], x, c);
        out[i + 3] = lo;
        let (lo, c) = mac(out[i + 4], b[4], x, c);
        out[i + 4] = lo;
        let (lo, c) = mac(out[i + 5], b[5], x, c);
        out[i + 5] = lo;
        out[i + 6] = c;
    }
    out
}

#[inline(never)]
pub(crate) fn sqr_6(a: [u64; 6]) -> [u64; 12] {
    let (r1, c) = mul_first(a[1], a[0], 0);
    let (r2, c) = mul_first(a[2], a[0], c);
    let (r3, c) = mul_first(a[3], a[0], c);
    let (r4, c) = mul_first(a[4], a[0], c);
    let (r5, r6) = mul_first(a[5], a[0], c);
    let (r3, c) = mac(r3, a[2], a[1], 0);
    let (r4, c) = mac(r4, a[3], a[1], c);
    let (r5, c) = mac(r5, a[4], a[1], c);
    let (r6, r7) = mac(r6, a[5], a[1], c);
    let (r5, c) = mac(r5, a[3], a[2], 0);
    let (r6, c) = mac(r6, a[4], a[2], c);
    let (r7, r8) = mac(r7, a[5], a[2], c);
    let (r7, c) = mac(r7, a[4], a[3], 0);
    let (r8, r9) = mac(r8, a[5], a[3], c);
    let (r9, r10) = mac(r9, a[5], a[4], 0);
    let r11 = r10 >> 63;
    let r10 = (r10 << 1) | (r9 >> 63);
    let r9 = (r9 << 1) | (r8 >> 63);
    let r8 = (r8 << 1) | (r7 >> 63);
    let r7 = (r7 << 1) | (r6 >> 63);
    let r6 = (r6 << 1) | (r5 >> 63);
    let r5 = (r5 << 1) | (r4 >> 63);
    let r4 = (r4 << 1) | (r3 >> 63);
    let r3 = (r3 << 1) | (r2 >> 63);
    let r2 = (r2 << 1) | (r1 >> 63);
    let r1 = r1 << 1;
    let mut out = [0, r1, r2, r3, r4, r5, r6, r7, r8, r9, r10, r11];
    let mut carry = 0u128;
    for (pair, &x) in out.chunks_exact_mut(2).zip(&a) {
        let prod = u128::from(x) * u128::from(x);
        let lo = u128::from(pair[0]) + u128::from(prod as u64) + carry;
        pair[0] = lo as u64;
        let hi = u128::from(pair[1]) + u128::from((prod >> 64) as u64) + (lo >> 64);
        pair[1] = hi as u64;
        carry = hi >> 64;
    }
    debug_assert_eq!(carry, 0);
    out
}

pub(crate) fn sqr_small_slices(a: &[u64]) -> ([u64; 12], usize) {
    let mut out = [0u64; 12];
    let n = a.len();
    for i in 0..n - 1 {
        let x = a[i];
        if x == 0 {
            continue;
        }
        let mut carry = 0u64;
        for (j, &y) in a[i + 1..].iter().enumerate() {
            let (lo, hi) = mac(out[2 * i + 1 + j], y, x, carry);
            out[2 * i + 1 + j] = lo;
            carry = hi;
        }
        out[i + n] = carry;
    }
    let mut dbl_carry = 0u64;
    for slot in &mut out[1..2 * n] {
        let v = *slot;
        *slot = (v << 1) | dbl_carry;
        dbl_carry = v >> 63;
    }
    let mut carry = 0u128;
    for (pair, &x) in out[..2 * n].chunks_exact_mut(2).zip(a) {
        let prod = u128::from(x) * u128::from(x);
        let lo = u128::from(pair[0]) + u128::from(prod as u64) + carry;
        pair[0] = lo as u64;
        let hi = u128::from(pair[1]) + u128::from((prod >> 64) as u64) + (lo >> 64);
        pair[1] = hi as u64;
        carry = hi >> 64;
    }
    debug_assert_eq!(carry, 0);
    (out, 2 * n)
}

pub(crate) fn mul_small_slices(a: &[u64], b: &[u64]) -> ([u64; 12], usize) {
    let mut out = [0u64; 12];
    if let Some((&x, rest)) = a.split_first() {
        if x != 0 {
            let mut carry = 0u64;
            for (slot, &y) in out[..b.len()].iter_mut().zip(b) {
                let (lo, hi) = mul_first(y, x, carry);
                *slot = lo;
                carry = hi;
            }
            out[b.len()] = carry;
        }
        for (offset, &x) in rest.iter().enumerate() {
            let i = offset + 1;
            if x == 0 {
                continue;
            }
            let mut carry = 0u64;
            for (j, &y) in b.iter().enumerate() {
                let (lo, hi) = mac(out[i + j], y, x, carry);
                out[i + j] = lo;
                carry = hi;
            }
            out[i + b.len()] = carry;
        }
    }
    (out, a.len() + b.len())
}

// Moller-Granlund algorithm 4 with one 64x64->128 mul and branchless mask fixes;
// adding u1 after the shift avoids a stray imul-by-1 and eliminates ~50/50 branches.
#[inline(always)]
pub(crate) fn div_by_reciprocal_u64(u1: u64, u0: u64, d: u64, v: u64) -> (u64, u64) {
    let sum = u128::from(v) * u128::from(u1) + u128::from(u0);
    let q0 = sum as u64;
    let mut q1 = ((sum >> 64) as u64).wrapping_add(u1).wrapping_add(1);
    let mut r = u0.wrapping_sub(q1.wrapping_mul(d));
    let too_high = r > q0;
    q1 = q1.wrapping_sub(u64::from(too_high));
    r = r.wrapping_add(d & u64::from(too_high).wrapping_neg());
    let too_low = r >= d;
    q1 = q1.wrapping_add(u64::from(too_low));
    r = r.wrapping_sub(d & u64::from(too_low).wrapping_neg());
    (q1, r)
}

// Branchless exact u128 refinement eliminates unpredictable decrement branches on
// random divisors; wrapping_sub is masked by over1 so q == 0 cannot underflow.
#[inline(always)]
pub(crate) fn refine_quotient(
    u1: u64,
    u0: u64,
    rem: &[u64],
    w2_idx: usize,
    d_top: u64,
    d_next: u64,
    reciprocal: u64,
) -> u64 {
    let (q, r, overflow) = if u1 < d_top {
        let (q, r) = div_by_reciprocal_u64(u1, u0, d_top, reciprocal);
        (q, r, false)
    } else {
        let (r, overflow) = u0.overflowing_add(d_top);
        (u64::MAX, r, overflow)
    };
    if overflow {
        return q;
    }
    let w2 = !rem[w2_idx];
    let prod = u128::from(q) * u128::from(d_next);
    let rhs = (u128::from(r) << 64) | u128::from(w2);
    let over1 = prod > rhs;
    let (r2, wrapped) = r.overflowing_add(d_top);
    let prod2 = prod.wrapping_sub(u128::from(d_next));
    let rhs2 = (u128::from(r2) << 64) | u128::from(w2);
    let over2 = over1 & !wrapped & (prod2 > rhs2);
    q.wrapping_sub(u64::from(over1) + u64::from(over2))
}

// Inlined into rem_reduce and div_long so divisor pointers and reciprocal stay in
// registers across quotient digits instead of spilling around a per-digit call.
#[inline(always)]
pub(crate) fn sub_mul_inverted(lower: &mut [u64], divisor: &[u64], q: u64) -> u64 {
    let mut borrow = 0u64;
    for (slot, &digit) in lower.iter_mut().zip(divisor.iter()) {
        let (lo, hi) = mac(*slot, digit, q, borrow);
        *slot = lo;
        borrow = hi;
    }
    borrow
}
