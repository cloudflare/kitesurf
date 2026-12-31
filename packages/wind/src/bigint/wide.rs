// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Native x86-64 u128 kernels for 64-bit BigInt multiply, square, and division.
//! Hardware 64x64->128 mul replaces the 32-bit-half paths tuned for WebAssembly.

use alloc::vec::Vec;
use core::cmp::Ordering;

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

// Computes columns n-1..=n+k of q1 * mu into out[0..k+2], omitting i+j < n-1.
// Omitted terms sum to < n * B^n, so out[2..] is within 1 of floor(q1*mu/B^(n+1)).
pub(crate) fn barrett_upper_half(q1: &[u64], mu: &[u64], n: usize, out: &mut [u64]) {
    debug_assert_eq!(mu.len(), n + 1);
    debug_assert_eq!(out.len(), q1.len() + 2);
    let x0 = q1[0];
    if x0 != 0 {
        let (lo0, c0) = mul_first(mu[n - 1], x0, 0);
        out[0] = lo0;
        let (lo1, c1) = mul_first(mu[n], x0, c0);
        out[1] = lo1;
        out[2] = c1;
    } else {
        out[0] = 0;
        out[1] = 0;
        out[2] = 0;
    }
    for (i, &x) in q1.iter().enumerate().skip(1) {
        if x == 0 {
            out[i + 2] = 0;
            continue;
        }
        let j_start = (n - 1).saturating_sub(i);
        let out_start = i + j_start - (n - 1);
        let mut carry = 0u64;
        for (slot, &m) in out[out_start..i + 2].iter_mut().zip(&mu[j_start..]) {
            let (lo, hi) = mac(*slot, m, x, carry);
            *slot = lo;
            carry = hi;
        }
        out[i + 2] = carry;
    }
}

// Computes the low n+1 limbs of q3 * m into out[0..n+1] (mod B^(n+1)).
// Products at index i+j >= n+1 vanish mod B^(n+1) and are skipped.
pub(crate) fn barrett_lower_half(q3: &[u64], m: &[u64], out: &mut [u64]) {
    let n = m.len();
    debug_assert_eq!(out.len(), n + 1);
    if q3.is_empty() {
        out.fill(0);
        return;
    }
    let x0 = q3[0];
    if x0 != 0 {
        let mut carry = 0u64;
        for (slot, &limb) in out[..n].iter_mut().zip(m) {
            let (lo, hi) = mul_first(limb, x0, carry);
            *slot = lo;
            carry = hi;
        }
        out[n] = carry;
    } else {
        out.fill(0);
    }
    let limit = q3.len().min(n + 1);
    for (i, &x) in q3[..limit].iter().enumerate().skip(1) {
        if x == 0 {
            continue;
        }
        let j_len = n + 1 - i;
        let mut carry = 0u64;
        for (slot, &limb) in out[i..n + 1].iter_mut().zip(&m[..j_len]) {
            let (lo, hi) = mac(*slot, limb, x, carry);
            *slot = lo;
            carry = hi;
        }
    }
}

#[inline(never)]
pub(crate) fn mul_8x8_into(a: &[u64; 8], b: &[u64; 8], out: &mut [u64; 16]) {
    let (r0, c) = mul_first(b[0], a[0], 0);
    let (r1, c) = mul_first(b[1], a[0], c);
    let (r2, c) = mul_first(b[2], a[0], c);
    let (r3, c) = mul_first(b[3], a[0], c);
    let (r4, c) = mul_first(b[4], a[0], c);
    let (r5, c) = mul_first(b[5], a[0], c);
    let (r6, c) = mul_first(b[6], a[0], c);
    let (r7, r8) = mul_first(b[7], a[0], c);
    out[0] = r0;
    out[1] = r1;
    out[2] = r2;
    out[3] = r3;
    out[4] = r4;
    out[5] = r5;
    out[6] = r6;
    out[7] = r7;
    out[8] = r8;
    out[9..].fill(0);
    for i in 1..8 {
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
        let (lo, c) = mac(out[i + 6], b[6], x, c);
        out[i + 6] = lo;
        let (lo, c) = mac(out[i + 7], b[7], x, c);
        out[i + 7] = lo;
        out[i + 8] = c;
    }
}

#[inline]
pub(crate) fn mul_8x8(a: [u64; 8], b: [u64; 8]) -> [u64; 16] {
    let mut out = [0u64; 16];
    mul_8x8_into(&a, &b, &mut out);
    out
}

#[inline(never)]
pub(crate) fn sqr_8_into(a: &[u64; 8], out: &mut [u64; 16]) {
    let (r1, c) = mul_first(a[1], a[0], 0);
    let (r2, c) = mul_first(a[2], a[0], c);
    let (r3, c) = mul_first(a[3], a[0], c);
    let (r4, c) = mul_first(a[4], a[0], c);
    let (r5, c) = mul_first(a[5], a[0], c);
    let (r6, c) = mul_first(a[6], a[0], c);
    let (r7, r8) = mul_first(a[7], a[0], c);
    let (r3, c) = mac(r3, a[2], a[1], 0);
    let (r4, c) = mac(r4, a[3], a[1], c);
    let (r5, c) = mac(r5, a[4], a[1], c);
    let (r6, c) = mac(r6, a[5], a[1], c);
    let (r7, c) = mac(r7, a[6], a[1], c);
    let (r8, r9) = mac(r8, a[7], a[1], c);
    let (r5, c) = mac(r5, a[3], a[2], 0);
    let (r6, c) = mac(r6, a[4], a[2], c);
    let (r7, c) = mac(r7, a[5], a[2], c);
    let (r8, c) = mac(r8, a[6], a[2], c);
    let (r9, r10) = mac(r9, a[7], a[2], c);
    let (r7, c) = mac(r7, a[4], a[3], 0);
    let (r8, c) = mac(r8, a[5], a[3], c);
    let (r9, c) = mac(r9, a[6], a[3], c);
    let (r10, r11) = mac(r10, a[7], a[3], c);
    let (r9, c) = mac(r9, a[5], a[4], 0);
    let (r10, c) = mac(r10, a[6], a[4], c);
    let (r11, r12) = mac(r11, a[7], a[4], c);
    let (r11, c) = mac(r11, a[6], a[5], 0);
    let (r12, r13) = mac(r12, a[7], a[5], c);
    let (r13, r14) = mac(r13, a[7], a[6], 0);
    let r15 = r14 >> 63;
    let r14 = (r14 << 1) | (r13 >> 63);
    let r13 = (r13 << 1) | (r12 >> 63);
    let r12 = (r12 << 1) | (r11 >> 63);
    let r11 = (r11 << 1) | (r10 >> 63);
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
    out[0] = 0;
    out[1] = r1;
    out[2] = r2;
    out[3] = r3;
    out[4] = r4;
    out[5] = r5;
    out[6] = r6;
    out[7] = r7;
    out[8] = r8;
    out[9] = r9;
    out[10] = r10;
    out[11] = r11;
    out[12] = r12;
    out[13] = r13;
    out[14] = r14;
    out[15] = r15;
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
}

#[inline]
pub(crate) fn sqr_8(a: [u64; 8]) -> [u64; 16] {
    let mut out = [0u64; 16];
    sqr_8_into(&a, &mut out);
    out
}

#[inline(never)]
pub(crate) fn mul_9x9_into(a: &[u64; 9], b: &[u64; 9], out: &mut [u64; 18]) {
    let a_lo: &[u64; 8] = a[..8].try_into().unwrap();
    let b_lo: &[u64; 8] = b[..8].try_into().unwrap();
    let out_lo: &mut [u64; 16] = (&mut out[..16]).try_into().unwrap();
    mul_8x8_into(a_lo, b_lo, out_lo);
    out[16] = 0;
    out[17] = 0;
    if a[8] != 0 {
        let x = a[8];
        let mut carry = 0u64;
        for i in 0..8 {
            let (l, h) = mac(out[8 + i], b[i], x, carry);
            out[8 + i] = l;
            carry = h;
        }
        out[16] = carry;
    }
    if b[8] != 0 {
        let y = b[8];
        let mut carry = 0u64;
        for i in 0..8 {
            let (l, h) = mac(out[8 + i], a[i], y, carry);
            out[8 + i] = l;
            carry = h;
        }
        let (l, h) = mac(out[16], a[8], y, carry);
        out[16] = l;
        out[17] = h;
    }
}

#[inline(never)]
pub(crate) fn sqr_9_into(a: &[u64; 9], out: &mut [u64; 18]) {
    let a_lo: &[u64; 8] = a[..8].try_into().unwrap();
    let out_lo: &mut [u64; 16] = (&mut out[..16]).try_into().unwrap();
    sqr_8_into(a_lo, out_lo);
    out[16] = 0;
    out[17] = 0;
    if a[8] != 0 {
        let x = a[8];
        let mut c1 = 0u64;
        for i in 0..8 {
            let (l, h) = mac(out[8 + i], a[i], x, c1);
            out[8 + i] = l;
            c1 = h;
        }
        let mut c2 = 0u64;
        for i in 0..8 {
            let (l, h) = mac(out[8 + i], a[i], x, c2);
            out[8 + i] = l;
            c2 = h;
        }
        let top = u128::from(x) * u128::from(x) + u128::from(c1) + u128::from(c2);
        out[16] = top as u64;
        out[17] = (top >> 64) as u64;
    }
}

fn abs_diff_limbs(a: &[u64], b: &[u64], out: &mut [u64]) -> bool {
    let mut i = a.len();
    let mut neg = false;
    while i > 0 {
        i -= 1;
        if a[i] != b[i] {
            neg = a[i] < b[i];
            break;
        }
    }
    let (hi, lo) = if neg { (b, a) } else { (a, b) };
    let mut borrow = false;
    for ((slot, &x), &y) in out.iter_mut().zip(hi).zip(lo) {
        let (d1, b1) = x.overflowing_sub(y);
        let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
        *slot = d2;
        borrow = b1 || b2;
    }
    debug_assert!(!borrow);
    neg
}

// Combines subtractive Karatsuba terms directly in out[..4*h] after z0 and z2 are
// written in place, avoiding zero-init memset and return-value memcpy calls.
fn karatsuba_add_mid(h: usize, zd: &[u64], same_sign: bool, out: &mut [u64]) {
    let n = 2 * h;
    let mut mid = [0u64; 32];
    let mid = &mut mid[..n];
    let mut s_carry = 0u64;
    for i in 0..n {
        let sum = u128::from(out[i]) + u128::from(out[n + i]) + u128::from(s_carry);
        mid[i] = sum as u64;
        s_carry = (sum >> 64) as u64;
    }
    if same_sign {
        let mut borrow = false;
        for i in 0..n {
            let (d1, b1) = mid[i].overflowing_sub(zd[i]);
            let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
            mid[i] = d2;
            borrow = b1 || b2;
        }
        s_carry = s_carry.wrapping_sub(u64::from(borrow));
    } else {
        let mut carry = false;
        for i in 0..n {
            let (s1, c1) = mid[i].overflowing_add(zd[i]);
            let (s2, c2) = s1.overflowing_add(u64::from(carry));
            mid[i] = s2;
            carry = c1 || c2;
        }
        s_carry += u64::from(carry);
    }
    let mut carry = false;
    for i in 0..n {
        let (s1, c1) = out[h + i].overflowing_add(mid[i]);
        let (s2, c2) = s1.overflowing_add(u64::from(carry));
        out[h + i] = s2;
        carry = c1 || c2;
    }
    let mut tail = s_carry + u64::from(carry);
    let mut idx = h + n;
    while tail != 0 {
        let (sum, wrapped) = out[idx].overflowing_add(tail);
        out[idx] = sum;
        tail = u64::from(wrapped);
        idx += 1;
    }
}

#[inline(never)]
pub(crate) fn mul_16x16_into(a: &[u64; 16], b: &[u64; 16], out: &mut [u64; 32]) {
    let a0: &[u64; 8] = a[..8].try_into().unwrap();
    let a1: &[u64; 8] = a[8..].try_into().unwrap();
    let b0: &[u64; 8] = b[..8].try_into().unwrap();
    let b1: &[u64; 8] = b[8..].try_into().unwrap();
    let mut da = [0u64; 8];
    let mut db = [0u64; 8];
    let sa = abs_diff_limbs(a1, a0, &mut da);
    let sb = abs_diff_limbs(b1, b0, &mut db);
    let z0: &mut [u64; 16] = (&mut out[..16]).try_into().unwrap();
    mul_8x8_into(a0, b0, z0);
    let z2: &mut [u64; 16] = (&mut out[16..]).try_into().unwrap();
    mul_8x8_into(a1, b1, z2);
    let mut zd = [0u64; 16];
    mul_8x8_into(&da, &db, &mut zd);
    karatsuba_add_mid(8, &zd, sa == sb, out);
}

#[inline(never)]
pub(crate) fn sqr_16_into(a: &[u64; 16], out: &mut [u64; 32]) {
    let a0: &[u64; 8] = a[..8].try_into().unwrap();
    let a1: &[u64; 8] = a[8..].try_into().unwrap();
    let mut da = [0u64; 8];
    let _ = abs_diff_limbs(a1, a0, &mut da);
    let z0: &mut [u64; 16] = (&mut out[..16]).try_into().unwrap();
    sqr_8_into(a0, z0);
    let z2: &mut [u64; 16] = (&mut out[16..]).try_into().unwrap();
    sqr_8_into(a1, z2);
    let mut zd = [0u64; 16];
    sqr_8_into(&da, &mut zd);
    karatsuba_add_mid(8, &zd, true, out);
}

#[inline(never)]
pub(crate) fn mul_32x32_into(a: &[u64; 32], b: &[u64; 32], out: &mut [u64; 64]) {
    let a0: &[u64; 16] = a[..16].try_into().unwrap();
    let a1: &[u64; 16] = a[16..].try_into().unwrap();
    let b0: &[u64; 16] = b[..16].try_into().unwrap();
    let b1: &[u64; 16] = b[16..].try_into().unwrap();
    let mut da = [0u64; 16];
    let mut db = [0u64; 16];
    let sa = abs_diff_limbs(a1, a0, &mut da);
    let sb = abs_diff_limbs(b1, b0, &mut db);
    let z0: &mut [u64; 32] = (&mut out[..32]).try_into().unwrap();
    mul_16x16_into(a0, b0, z0);
    let z2: &mut [u64; 32] = (&mut out[32..]).try_into().unwrap();
    mul_16x16_into(a1, b1, z2);
    let mut zd = [0u64; 32];
    mul_16x16_into(&da, &db, &mut zd);
    karatsuba_add_mid(16, &zd, sa == sb, out);
}

#[inline(never)]
pub(crate) fn sqr_32_into(a: &[u64; 32], out: &mut [u64; 64]) {
    let a0: &[u64; 16] = a[..16].try_into().unwrap();
    let a1: &[u64; 16] = a[16..].try_into().unwrap();
    let mut da = [0u64; 16];
    let _ = abs_diff_limbs(a1, a0, &mut da);
    let z0: &mut [u64; 32] = (&mut out[..32]).try_into().unwrap();
    sqr_16_into(a0, z0);
    let z2: &mut [u64; 32] = (&mut out[32..]).try_into().unwrap();
    sqr_16_into(a1, z2);
    let mut zd = [0u64; 32];
    sqr_16_into(&da, &mut zd);
    karatsuba_add_mid(16, &zd, true, out);
}

// Specialized 6-limb Barrett reduction for 384-bit moduli without stack zeroing or
// per-digit quotient stalls; top r6 terms wrap because column 7 vanishes mod B^7.
#[inline(never)]
pub(crate) fn barrett_reduce_6(x: &[u64], m: &[u64; 6], mu: &[u64; 7]) -> [u64; 6] {
    debug_assert!((6..=12).contains(&x.len()));
    let q = [
        x[5],
        x.get(6).copied().unwrap_or(0),
        x.get(7).copied().unwrap_or(0),
        x.get(8).copied().unwrap_or(0),
        x.get(9).copied().unwrap_or(0),
        x.get(10).copied().unwrap_or(0),
        x.get(11).copied().unwrap_or(0),
    ];
    let (mut o0, c0) = mul_first(mu[5], q[0], 0);
    let (mut o1, c1) = mul_first(mu[6], q[0], c0);
    let mut o2 = c1;
    let (lo, c) = mac(o0, mu[4], q[1], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[5], q[1], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[6], q[1], c);
    o2 = lo;
    let mut o3 = c;
    let (lo, c) = mac(o0, mu[3], q[2], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[4], q[2], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[5], q[2], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[6], q[2], c);
    o3 = lo;
    let mut o4 = c;
    let (lo, c) = mac(o0, mu[2], q[3], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[3], q[3], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[4], q[3], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[5], q[3], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[6], q[3], c);
    o4 = lo;
    let mut o5 = c;
    let (lo, c) = mac(o0, mu[1], q[4], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[2], q[4], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[3], q[4], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[4], q[4], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[5], q[4], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[6], q[4], c);
    o5 = lo;
    let mut o6 = c;
    let (_, c) = mac(o0, mu[0], q[5], 0);
    let (lo, c) = mac(o1, mu[1], q[5], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[2], q[5], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[3], q[5], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[4], q[5], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[5], q[5], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[6], q[5], c);
    o6 = lo;
    let mut o7 = c;
    let (_, c) = mac(o1, mu[0], q[6], 0);
    let (lo, c) = mac(o2, mu[1], q[6], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[2], q[6], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[3], q[6], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[4], q[6], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[5], q[6], c);
    o6 = lo;
    let (lo, c) = mac(o7, mu[6], q[6], c);
    o7 = lo;
    let o8 = c;
    let a0 = o2;
    let a1 = o3;
    let a2 = o4;
    let a3 = o5;
    let a4 = o6;
    let a5 = o7;
    let a6 = o8;
    let (r0, c) = mul_first(m[0], a0, 0);
    let (mut r1, c) = mul_first(m[1], a0, c);
    let (mut r2, c) = mul_first(m[2], a0, c);
    let (mut r3, c) = mul_first(m[3], a0, c);
    let (mut r4, c) = mul_first(m[4], a0, c);
    let (mut r5, c) = mul_first(m[5], a0, c);
    let mut r6 = c;
    let (lo, c) = mac(r1, m[0], a1, 0);
    r1 = lo;
    let (lo, c) = mac(r2, m[1], a1, c);
    r2 = lo;
    let (lo, c) = mac(r3, m[2], a1, c);
    r3 = lo;
    let (lo, c) = mac(r4, m[3], a1, c);
    r4 = lo;
    let (lo, c) = mac(r5, m[4], a1, c);
    r5 = lo;
    r6 = r6.wrapping_add(m[5].wrapping_mul(a1)).wrapping_add(c);
    let (lo, c) = mac(r2, m[0], a2, 0);
    r2 = lo;
    let (lo, c) = mac(r3, m[1], a2, c);
    r3 = lo;
    let (lo, c) = mac(r4, m[2], a2, c);
    r4 = lo;
    let (lo, c) = mac(r5, m[3], a2, c);
    r5 = lo;
    r6 = r6.wrapping_add(m[4].wrapping_mul(a2)).wrapping_add(c);
    let (lo, c) = mac(r3, m[0], a3, 0);
    r3 = lo;
    let (lo, c) = mac(r4, m[1], a3, c);
    r4 = lo;
    let (lo, c) = mac(r5, m[2], a3, c);
    r5 = lo;
    r6 = r6.wrapping_add(m[3].wrapping_mul(a3)).wrapping_add(c);
    let (lo, c) = mac(r4, m[0], a4, 0);
    r4 = lo;
    let (lo, c) = mac(r5, m[1], a4, c);
    r5 = lo;
    r6 = r6.wrapping_add(m[2].wrapping_mul(a4)).wrapping_add(c);
    let (lo, c) = mac(r5, m[0], a5, 0);
    r5 = lo;
    r6 = r6.wrapping_add(m[1].wrapping_mul(a5)).wrapping_add(c);
    r6 = r6.wrapping_add(m[0].wrapping_mul(a6));
    let x0 = x[0];
    let x1 = x[1];
    let x2 = x[2];
    let x3 = x[3];
    let x4 = x[4];
    let x5 = x[5];
    let x6 = x.get(6).copied().unwrap_or(0);
    let (d0, b0) = x0.overflowing_sub(r0);
    let (d1, b1a) = x1.overflowing_sub(r1);
    let (d1, b1b) = d1.overflowing_sub(u64::from(b0));
    let (d2, b2a) = x2.overflowing_sub(r2);
    let (d2, b2b) = d2.overflowing_sub(u64::from(b1a || b1b));
    let (d3, b3a) = x3.overflowing_sub(r3);
    let (d3, b3b) = d3.overflowing_sub(u64::from(b2a || b2b));
    let (d4, b4a) = x4.overflowing_sub(r4);
    let (d4, b4b) = d4.overflowing_sub(u64::from(b3a || b3b));
    let (d5, b5a) = x5.overflowing_sub(r5);
    let (d5, b5b) = d5.overflowing_sub(u64::from(b4a || b4b));
    let (d6, b6a) = x6.overflowing_sub(r6);
    let (d6, b6b) = d6.overflowing_sub(u64::from(b5a || b5b));
    let _ = (b6a, b6b);
    let mut r = [d0, d1, d2, d3, d4, d5];
    let mut r6 = d6;
    while r6 != 0 || (r[5], r[4], r[3], r[2], r[1], r[0]) >= (m[5], m[4], m[3], m[2], m[1], m[0]) {
        let (d0, b0) = r[0].overflowing_sub(m[0]);
        let (d1, b1a) = r[1].overflowing_sub(m[1]);
        let (d1, b1b) = d1.overflowing_sub(u64::from(b0));
        let (d2, b2a) = r[2].overflowing_sub(m[2]);
        let (d2, b2b) = d2.overflowing_sub(u64::from(b1a || b1b));
        let (d3, b3a) = r[3].overflowing_sub(m[3]);
        let (d3, b3b) = d3.overflowing_sub(u64::from(b2a || b2b));
        let (d4, b4a) = r[4].overflowing_sub(m[4]);
        let (d4, b4b) = d4.overflowing_sub(u64::from(b3a || b3b));
        let (d5, b5a) = r[5].overflowing_sub(m[5]);
        let (d5, b5b) = d5.overflowing_sub(u64::from(b4a || b4b));
        r = [d0, d1, d2, d3, d4, d5];
        r6 = r6.wrapping_sub(u64::from(b5a || b5b));
    }
    r
}

// Specialized 8-limb Barrett reduction for 512-bit moduli without stack zeroing or
// per-digit quotient stalls; top r8 terms wrap because column 9 vanishes mod B^9.
#[inline(never)]
pub(crate) fn barrett_reduce_8(x: &[u64], m: &[u64; 8], mu: &[u64; 9]) -> [u64; 8] {
    debug_assert!((8..=16).contains(&x.len()));
    let q = [
        x[7],
        x.get(8).copied().unwrap_or(0),
        x.get(9).copied().unwrap_or(0),
        x.get(10).copied().unwrap_or(0),
        x.get(11).copied().unwrap_or(0),
        x.get(12).copied().unwrap_or(0),
        x.get(13).copied().unwrap_or(0),
        x.get(14).copied().unwrap_or(0),
        x.get(15).copied().unwrap_or(0),
    ];
    let (mut o0, c0) = mul_first(mu[7], q[0], 0);
    let (mut o1, c1) = mul_first(mu[8], q[0], c0);
    let mut o2 = c1;
    let (lo, c) = mac(o0, mu[6], q[1], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[7], q[1], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[8], q[1], c);
    o2 = lo;
    let mut o3 = c;
    let (lo, c) = mac(o0, mu[5], q[2], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[6], q[2], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[7], q[2], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[8], q[2], c);
    o3 = lo;
    let mut o4 = c;
    let (lo, c) = mac(o0, mu[4], q[3], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[5], q[3], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[6], q[3], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[7], q[3], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[8], q[3], c);
    o4 = lo;
    let mut o5 = c;
    let (lo, c) = mac(o0, mu[3], q[4], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[4], q[4], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[5], q[4], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[6], q[4], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[7], q[4], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[8], q[4], c);
    o5 = lo;
    let mut o6 = c;
    let (lo, c) = mac(o0, mu[2], q[5], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[3], q[5], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[4], q[5], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[5], q[5], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[6], q[5], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[7], q[5], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[8], q[5], c);
    o6 = lo;
    let mut o7 = c;
    let (lo, c) = mac(o0, mu[1], q[6], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[2], q[6], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[3], q[6], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[4], q[6], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[5], q[6], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[6], q[6], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[7], q[6], c);
    o6 = lo;
    let (lo, c) = mac(o7, mu[8], q[6], c);
    o7 = lo;
    let mut o8 = c;
    let (_, c) = mac(o0, mu[0], q[7], 0);
    let (lo, c) = mac(o1, mu[1], q[7], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[2], q[7], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[3], q[7], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[4], q[7], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[5], q[7], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[6], q[7], c);
    o6 = lo;
    let (lo, c) = mac(o7, mu[7], q[7], c);
    o7 = lo;
    let (lo, c) = mac(o8, mu[8], q[7], c);
    o8 = lo;
    let mut o9 = c;
    let (_, c) = mac(o1, mu[0], q[8], 0);
    let (lo, c) = mac(o2, mu[1], q[8], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[2], q[8], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[3], q[8], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[4], q[8], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[5], q[8], c);
    o6 = lo;
    let (lo, c) = mac(o7, mu[6], q[8], c);
    o7 = lo;
    let (lo, c) = mac(o8, mu[7], q[8], c);
    o8 = lo;
    let (lo, c) = mac(o9, mu[8], q[8], c);
    o9 = lo;
    let o10 = c;
    let a0 = o2;
    let a1 = o3;
    let a2 = o4;
    let a3 = o5;
    let a4 = o6;
    let a5 = o7;
    let a6 = o8;
    let a7 = o9;
    let a8 = o10;
    let (r0, c) = mul_first(m[0], a0, 0);
    let (mut r1, c) = mul_first(m[1], a0, c);
    let (mut r2, c) = mul_first(m[2], a0, c);
    let (mut r3, c) = mul_first(m[3], a0, c);
    let (mut r4, c) = mul_first(m[4], a0, c);
    let (mut r5, c) = mul_first(m[5], a0, c);
    let (mut r6, c) = mul_first(m[6], a0, c);
    let (mut r7, c) = mul_first(m[7], a0, c);
    let mut r8 = c;
    let (lo, c) = mac(r1, m[0], a1, 0);
    r1 = lo;
    let (lo, c) = mac(r2, m[1], a1, c);
    r2 = lo;
    let (lo, c) = mac(r3, m[2], a1, c);
    r3 = lo;
    let (lo, c) = mac(r4, m[3], a1, c);
    r4 = lo;
    let (lo, c) = mac(r5, m[4], a1, c);
    r5 = lo;
    let (lo, c) = mac(r6, m[5], a1, c);
    r6 = lo;
    let (lo, c) = mac(r7, m[6], a1, c);
    r7 = lo;
    r8 = r8.wrapping_add(m[7].wrapping_mul(a1)).wrapping_add(c);
    let (lo, c) = mac(r2, m[0], a2, 0);
    r2 = lo;
    let (lo, c) = mac(r3, m[1], a2, c);
    r3 = lo;
    let (lo, c) = mac(r4, m[2], a2, c);
    r4 = lo;
    let (lo, c) = mac(r5, m[3], a2, c);
    r5 = lo;
    let (lo, c) = mac(r6, m[4], a2, c);
    r6 = lo;
    let (lo, c) = mac(r7, m[5], a2, c);
    r7 = lo;
    r8 = r8.wrapping_add(m[6].wrapping_mul(a2)).wrapping_add(c);
    let (lo, c) = mac(r3, m[0], a3, 0);
    r3 = lo;
    let (lo, c) = mac(r4, m[1], a3, c);
    r4 = lo;
    let (lo, c) = mac(r5, m[2], a3, c);
    r5 = lo;
    let (lo, c) = mac(r6, m[3], a3, c);
    r6 = lo;
    let (lo, c) = mac(r7, m[4], a3, c);
    r7 = lo;
    r8 = r8.wrapping_add(m[5].wrapping_mul(a3)).wrapping_add(c);
    let (lo, c) = mac(r4, m[0], a4, 0);
    r4 = lo;
    let (lo, c) = mac(r5, m[1], a4, c);
    r5 = lo;
    let (lo, c) = mac(r6, m[2], a4, c);
    r6 = lo;
    let (lo, c) = mac(r7, m[3], a4, c);
    r7 = lo;
    r8 = r8.wrapping_add(m[4].wrapping_mul(a4)).wrapping_add(c);
    let (lo, c) = mac(r5, m[0], a5, 0);
    r5 = lo;
    let (lo, c) = mac(r6, m[1], a5, c);
    r6 = lo;
    let (lo, c) = mac(r7, m[2], a5, c);
    r7 = lo;
    r8 = r8.wrapping_add(m[3].wrapping_mul(a5)).wrapping_add(c);
    let (lo, c) = mac(r6, m[0], a6, 0);
    r6 = lo;
    let (lo, c) = mac(r7, m[1], a6, c);
    r7 = lo;
    r8 = r8.wrapping_add(m[2].wrapping_mul(a6)).wrapping_add(c);
    let (lo, c) = mac(r7, m[0], a7, 0);
    r7 = lo;
    r8 = r8.wrapping_add(m[1].wrapping_mul(a7)).wrapping_add(c);
    r8 = r8.wrapping_add(m[0].wrapping_mul(a8));
    let x0 = x[0];
    let x1 = x[1];
    let x2 = x[2];
    let x3 = x[3];
    let x4 = x[4];
    let x5 = x[5];
    let x6 = x[6];
    let x7 = x[7];
    let x8 = x.get(8).copied().unwrap_or(0);
    let (d0, b0) = x0.overflowing_sub(r0);
    let (d1, b1a) = x1.overflowing_sub(r1);
    let (d1, b1b) = d1.overflowing_sub(u64::from(b0));
    let (d2, b2a) = x2.overflowing_sub(r2);
    let (d2, b2b) = d2.overflowing_sub(u64::from(b1a || b1b));
    let (d3, b3a) = x3.overflowing_sub(r3);
    let (d3, b3b) = d3.overflowing_sub(u64::from(b2a || b2b));
    let (d4, b4a) = x4.overflowing_sub(r4);
    let (d4, b4b) = d4.overflowing_sub(u64::from(b3a || b3b));
    let (d5, b5a) = x5.overflowing_sub(r5);
    let (d5, b5b) = d5.overflowing_sub(u64::from(b4a || b4b));
    let (d6, b6a) = x6.overflowing_sub(r6);
    let (d6, b6b) = d6.overflowing_sub(u64::from(b5a || b5b));
    let (d7, b7a) = x7.overflowing_sub(r7);
    let (d7, b7b) = d7.overflowing_sub(u64::from(b6a || b6b));
    let (d8, b8a) = x8.overflowing_sub(r8);
    let (d8, b8b) = d8.overflowing_sub(u64::from(b7a || b7b));
    let _ = (b8a, b8b);
    let mut r = [d0, d1, d2, d3, d4, d5, d6, d7];
    let mut r8 = d8;
    while r8 != 0
        || (r[7], r[6], r[5], r[4], r[3], r[2], r[1], r[0])
            >= (m[7], m[6], m[5], m[4], m[3], m[2], m[1], m[0])
    {
        let (d0, b0) = r[0].overflowing_sub(m[0]);
        let (d1, b1a) = r[1].overflowing_sub(m[1]);
        let (d1, b1b) = d1.overflowing_sub(u64::from(b0));
        let (d2, b2a) = r[2].overflowing_sub(m[2]);
        let (d2, b2b) = d2.overflowing_sub(u64::from(b1a || b1b));
        let (d3, b3a) = r[3].overflowing_sub(m[3]);
        let (d3, b3b) = d3.overflowing_sub(u64::from(b2a || b2b));
        let (d4, b4a) = r[4].overflowing_sub(m[4]);
        let (d4, b4b) = d4.overflowing_sub(u64::from(b3a || b3b));
        let (d5, b5a) = r[5].overflowing_sub(m[5]);
        let (d5, b5b) = d5.overflowing_sub(u64::from(b4a || b4b));
        let (d6, b6a) = r[6].overflowing_sub(m[6]);
        let (d6, b6b) = d6.overflowing_sub(u64::from(b5a || b5b));
        let (d7, b7a) = r[7].overflowing_sub(m[7]);
        let (d7, b7b) = d7.overflowing_sub(u64::from(b6a || b6b));
        r = [d0, d1, d2, d3, d4, d5, d6, d7];
        r8 = r8.wrapping_sub(u64::from(b7a || b7b));
    }
    r
}

fn cmp_fixed(a: &[u64], b: &[u64]) -> Ordering {
    let mut i = a.len();
    while i > 0 {
        i -= 1;
        if a[i] != b[i] {
            return a[i].cmp(&b[i]);
        }
    }
    Ordering::Equal
}

// Specialized 9-limb Barrett reduction for 513-bit moduli without stack zeroing or
// per-digit quotient stalls; top r9 terms wrap because column 10 vanishes mod B^10.
#[inline(never)]
pub(crate) fn barrett_reduce_9(x: &[u64], m: &[u64; 9], mu: &[u64; 10]) -> [u64; 9] {
    debug_assert!((9..=18).contains(&x.len()));
    let q = [
        x[8],
        x.get(9).copied().unwrap_or(0),
        x.get(10).copied().unwrap_or(0),
        x.get(11).copied().unwrap_or(0),
        x.get(12).copied().unwrap_or(0),
        x.get(13).copied().unwrap_or(0),
        x.get(14).copied().unwrap_or(0),
        x.get(15).copied().unwrap_or(0),
        x.get(16).copied().unwrap_or(0),
        x.get(17).copied().unwrap_or(0),
    ];
    let (mut o0, c0) = mul_first(mu[8], q[0], 0);
    let (mut o1, c1) = mul_first(mu[9], q[0], c0);
    let mut o2 = c1;
    let (lo, c) = mac(o0, mu[7], q[1], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[8], q[1], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[9], q[1], c);
    o2 = lo;
    let mut o3 = c;
    let (lo, c) = mac(o0, mu[6], q[2], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[7], q[2], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[8], q[2], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[9], q[2], c);
    o3 = lo;
    let mut o4 = c;
    let (lo, c) = mac(o0, mu[5], q[3], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[6], q[3], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[7], q[3], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[8], q[3], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[9], q[3], c);
    o4 = lo;
    let mut o5 = c;
    let (lo, c) = mac(o0, mu[4], q[4], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[5], q[4], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[6], q[4], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[7], q[4], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[8], q[4], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[9], q[4], c);
    o5 = lo;
    let mut o6 = c;
    let (lo, c) = mac(o0, mu[3], q[5], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[4], q[5], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[5], q[5], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[6], q[5], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[7], q[5], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[8], q[5], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[9], q[5], c);
    o6 = lo;
    let mut o7 = c;
    let (lo, c) = mac(o0, mu[2], q[6], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[3], q[6], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[4], q[6], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[5], q[6], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[6], q[6], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[7], q[6], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[8], q[6], c);
    o6 = lo;
    let (lo, c) = mac(o7, mu[9], q[6], c);
    o7 = lo;
    let mut o8 = c;
    let (lo, c) = mac(o0, mu[1], q[7], 0);
    o0 = lo;
    let (lo, c) = mac(o1, mu[2], q[7], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[3], q[7], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[4], q[7], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[5], q[7], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[6], q[7], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[7], q[7], c);
    o6 = lo;
    let (lo, c) = mac(o7, mu[8], q[7], c);
    o7 = lo;
    let (lo, c) = mac(o8, mu[9], q[7], c);
    o8 = lo;
    let mut o9 = c;
    let (_, c) = mac(o0, mu[0], q[8], 0);
    let (lo, c) = mac(o1, mu[1], q[8], c);
    o1 = lo;
    let (lo, c) = mac(o2, mu[2], q[8], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[3], q[8], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[4], q[8], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[5], q[8], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[6], q[8], c);
    o6 = lo;
    let (lo, c) = mac(o7, mu[7], q[8], c);
    o7 = lo;
    let (lo, c) = mac(o8, mu[8], q[8], c);
    o8 = lo;
    let (lo, c) = mac(o9, mu[9], q[8], c);
    o9 = lo;
    let mut o10 = c;
    let (_, c) = mac(o1, mu[0], q[9], 0);
    let (lo, c) = mac(o2, mu[1], q[9], c);
    o2 = lo;
    let (lo, c) = mac(o3, mu[2], q[9], c);
    o3 = lo;
    let (lo, c) = mac(o4, mu[3], q[9], c);
    o4 = lo;
    let (lo, c) = mac(o5, mu[4], q[9], c);
    o5 = lo;
    let (lo, c) = mac(o6, mu[5], q[9], c);
    o6 = lo;
    let (lo, c) = mac(o7, mu[6], q[9], c);
    o7 = lo;
    let (lo, c) = mac(o8, mu[7], q[9], c);
    o8 = lo;
    let (lo, c) = mac(o9, mu[8], q[9], c);
    o9 = lo;
    let (lo, c) = mac(o10, mu[9], q[9], c);
    o10 = lo;
    let o11 = c;
    let a0 = o2;
    let a1 = o3;
    let a2 = o4;
    let a3 = o5;
    let a4 = o6;
    let a5 = o7;
    let a6 = o8;
    let a7 = o9;
    let a8 = o10;
    let a9 = o11;
    let (r0, c) = mul_first(m[0], a0, 0);
    let (mut r1, c) = mul_first(m[1], a0, c);
    let (mut r2, c) = mul_first(m[2], a0, c);
    let (mut r3, c) = mul_first(m[3], a0, c);
    let (mut r4, c) = mul_first(m[4], a0, c);
    let (mut r5, c) = mul_first(m[5], a0, c);
    let (mut r6, c) = mul_first(m[6], a0, c);
    let (mut r7, c) = mul_first(m[7], a0, c);
    let (mut r8, c) = mul_first(m[8], a0, c);
    let mut r9 = c;
    let (lo, c) = mac(r1, m[0], a1, 0);
    r1 = lo;
    let (lo, c) = mac(r2, m[1], a1, c);
    r2 = lo;
    let (lo, c) = mac(r3, m[2], a1, c);
    r3 = lo;
    let (lo, c) = mac(r4, m[3], a1, c);
    r4 = lo;
    let (lo, c) = mac(r5, m[4], a1, c);
    r5 = lo;
    let (lo, c) = mac(r6, m[5], a1, c);
    r6 = lo;
    let (lo, c) = mac(r7, m[6], a1, c);
    r7 = lo;
    let (lo, c) = mac(r8, m[7], a1, c);
    r8 = lo;
    r9 = r9.wrapping_add(m[8].wrapping_mul(a1)).wrapping_add(c);
    let (lo, c) = mac(r2, m[0], a2, 0);
    r2 = lo;
    let (lo, c) = mac(r3, m[1], a2, c);
    r3 = lo;
    let (lo, c) = mac(r4, m[2], a2, c);
    r4 = lo;
    let (lo, c) = mac(r5, m[3], a2, c);
    r5 = lo;
    let (lo, c) = mac(r6, m[4], a2, c);
    r6 = lo;
    let (lo, c) = mac(r7, m[5], a2, c);
    r7 = lo;
    let (lo, c) = mac(r8, m[6], a2, c);
    r8 = lo;
    r9 = r9.wrapping_add(m[7].wrapping_mul(a2)).wrapping_add(c);
    let (lo, c) = mac(r3, m[0], a3, 0);
    r3 = lo;
    let (lo, c) = mac(r4, m[1], a3, c);
    r4 = lo;
    let (lo, c) = mac(r5, m[2], a3, c);
    r5 = lo;
    let (lo, c) = mac(r6, m[3], a3, c);
    r6 = lo;
    let (lo, c) = mac(r7, m[4], a3, c);
    r7 = lo;
    let (lo, c) = mac(r8, m[5], a3, c);
    r8 = lo;
    r9 = r9.wrapping_add(m[6].wrapping_mul(a3)).wrapping_add(c);
    let (lo, c) = mac(r4, m[0], a4, 0);
    r4 = lo;
    let (lo, c) = mac(r5, m[1], a4, c);
    r5 = lo;
    let (lo, c) = mac(r6, m[2], a4, c);
    r6 = lo;
    let (lo, c) = mac(r7, m[3], a4, c);
    r7 = lo;
    let (lo, c) = mac(r8, m[4], a4, c);
    r8 = lo;
    r9 = r9.wrapping_add(m[5].wrapping_mul(a4)).wrapping_add(c);
    let (lo, c) = mac(r5, m[0], a5, 0);
    r5 = lo;
    let (lo, c) = mac(r6, m[1], a5, c);
    r6 = lo;
    let (lo, c) = mac(r7, m[2], a5, c);
    r7 = lo;
    let (lo, c) = mac(r8, m[3], a5, c);
    r8 = lo;
    r9 = r9.wrapping_add(m[4].wrapping_mul(a5)).wrapping_add(c);
    let (lo, c) = mac(r6, m[0], a6, 0);
    r6 = lo;
    let (lo, c) = mac(r7, m[1], a6, c);
    r7 = lo;
    let (lo, c) = mac(r8, m[2], a6, c);
    r8 = lo;
    r9 = r9.wrapping_add(m[3].wrapping_mul(a6)).wrapping_add(c);
    let (lo, c) = mac(r7, m[0], a7, 0);
    r7 = lo;
    let (lo, c) = mac(r8, m[1], a7, c);
    r8 = lo;
    r9 = r9.wrapping_add(m[2].wrapping_mul(a7)).wrapping_add(c);
    let (lo, c) = mac(r8, m[0], a8, 0);
    r8 = lo;
    r9 = r9.wrapping_add(m[1].wrapping_mul(a8)).wrapping_add(c);
    r9 = r9.wrapping_add(m[0].wrapping_mul(a9));
    let x0 = x[0];
    let x1 = x[1];
    let x2 = x[2];
    let x3 = x[3];
    let x4 = x[4];
    let x5 = x[5];
    let x6 = x[6];
    let x7 = x[7];
    let x8 = x[8];
    let x9 = x.get(9).copied().unwrap_or(0);
    let (d0, b0) = x0.overflowing_sub(r0);
    let (d1, b1a) = x1.overflowing_sub(r1);
    let (d1, b1b) = d1.overflowing_sub(u64::from(b0));
    let (d2, b2a) = x2.overflowing_sub(r2);
    let (d2, b2b) = d2.overflowing_sub(u64::from(b1a || b1b));
    let (d3, b3a) = x3.overflowing_sub(r3);
    let (d3, b3b) = d3.overflowing_sub(u64::from(b2a || b2b));
    let (d4, b4a) = x4.overflowing_sub(r4);
    let (d4, b4b) = d4.overflowing_sub(u64::from(b3a || b3b));
    let (d5, b5a) = x5.overflowing_sub(r5);
    let (d5, b5b) = d5.overflowing_sub(u64::from(b4a || b4b));
    let (d6, b6a) = x6.overflowing_sub(r6);
    let (d6, b6b) = d6.overflowing_sub(u64::from(b5a || b5b));
    let (d7, b7a) = x7.overflowing_sub(r7);
    let (d7, b7b) = d7.overflowing_sub(u64::from(b6a || b6b));
    let (d8, b8a) = x8.overflowing_sub(r8);
    let (d8, b8b) = d8.overflowing_sub(u64::from(b7a || b7b));
    let (d9, b9a) = x9.overflowing_sub(r9);
    let (d9, b9b) = d9.overflowing_sub(u64::from(b8a || b8b));
    let _ = (b9a, b9b);
    let mut r = [d0, d1, d2, d3, d4, d5, d6, d7, d8];
    let mut r9 = d9;
    while r9 != 0 || cmp_fixed(&r, m) != Ordering::Less {
        let (d0, b0) = r[0].overflowing_sub(m[0]);
        let (d1, b1a) = r[1].overflowing_sub(m[1]);
        let (d1, b1b) = d1.overflowing_sub(u64::from(b0));
        let (d2, b2a) = r[2].overflowing_sub(m[2]);
        let (d2, b2b) = d2.overflowing_sub(u64::from(b1a || b1b));
        let (d3, b3a) = r[3].overflowing_sub(m[3]);
        let (d3, b3b) = d3.overflowing_sub(u64::from(b2a || b2b));
        let (d4, b4a) = r[4].overflowing_sub(m[4]);
        let (d4, b4b) = d4.overflowing_sub(u64::from(b3a || b3b));
        let (d5, b5a) = r[5].overflowing_sub(m[5]);
        let (d5, b5b) = d5.overflowing_sub(u64::from(b4a || b4b));
        let (d6, b6a) = r[6].overflowing_sub(m[6]);
        let (d6, b6b) = d6.overflowing_sub(u64::from(b5a || b5b));
        let (d7, b7a) = r[7].overflowing_sub(m[7]);
        let (d7, b7b) = d7.overflowing_sub(u64::from(b6a || b6b));
        let (d8, b8a) = r[8].overflowing_sub(m[8]);
        let (d8, b8b) = d8.overflowing_sub(u64::from(b7a || b7b));
        r = [d0, d1, d2, d3, d4, d5, d6, d7, d8];
        r9 = r9.wrapping_sub(u64::from(b8a || b8b));
    }
    r
}

fn barrett_finish(x: &[u64], r2: &[u64], r2_hi: u64, m: &[u64], out: &mut [u64]) {
    let n = m.len();
    let x_hi = x.get(n).copied().unwrap_or(0);
    let mut borrow = false;
    for i in 0..n {
        let xi = x.get(i).copied().unwrap_or(0);
        let (d1, b1) = xi.overflowing_sub(r2[i]);
        let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
        out[i] = d2;
        borrow = b1 || b2;
    }
    let (d_hi, b_hi) = x_hi.overflowing_sub(r2_hi);
    let (mut r_hi, b_hi2) = d_hi.overflowing_sub(u64::from(borrow));
    let _ = (b_hi, b_hi2);
    while r_hi != 0 || cmp_fixed(out, m) != Ordering::Less {
        let mut sub_borrow = false;
        for i in 0..n {
            let (d1, b1) = out[i].overflowing_sub(m[i]);
            let (d2, b2) = d1.overflowing_sub(u64::from(sub_borrow));
            out[i] = d2;
            sub_borrow = b1 || b2;
        }
        r_hi = r_hi.wrapping_sub(u64::from(sub_borrow));
    }
}

// Uses in-place 32x32 Karatsuba for q1*mu and compact barrett_lower_half for q3*m,
// keeping 2048-bit modular reduction fast without unrolling 1024-limb loops.
#[inline(never)]
pub(crate) fn barrett_reduce_32(x: &[u64], m: &[u64; 32], mu: &[u64; 33]) -> [u64; 32] {
    debug_assert!((32..=64).contains(&x.len()));
    let q1_lo: [u64; 32] = core::array::from_fn(|i| x.get(31 + i).copied().unwrap_or(0));
    let q1_hi = x.get(63).copied().unwrap_or(0);
    let mu_lo: [u64; 32] = core::array::from_fn(|i| mu[i]);
    let mu_hi = mu[32];
    let mut prod = [0u64; 64];
    mul_32x32_into(&q1_lo, &mu_lo, &mut prod);
    let mut carry = 0u64;
    for i in 0..32 {
        let (lo, hi) = mac(prod[32 + i], q1_lo[i], mu_hi, carry);
        prod[32 + i] = lo;
        carry = hi;
    }
    let c_top_first = carry;
    let mut carry2 = 0u64;
    for i in 0..32 {
        let (lo, hi) = mac(prod[32 + i], mu_lo[i], q1_hi, carry2);
        prod[32 + i] = lo;
        carry2 = hi;
    }
    let (c_top, c_top2) = mac(c_top_first, mu_hi, q1_hi, carry2);
    let q3: [u64; 33] = core::array::from_fn(|i| match i {
        31 => c_top,
        32 => c_top2,
        _ => prod[33 + i],
    });
    let mut r2 = [0u64; 33];
    barrett_lower_half(super::arith::trim_slice(&q3), m, &mut r2);
    let mut out = [0u64; 32];
    barrett_finish(x, &r2[..32], r2[32], m, &mut out);
    out
}
