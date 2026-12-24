// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! BigInt division and remainder on 64-bit limbs with reusable scratch buffers and divisor
//! caching.

use arrayvec::ArrayVec;
use crate::bigint::{BigInt, BigUint, Sign};

const MAX_CACHED_LIMBS: usize = 2048;
const MAX_DIVISOR_LIMBS: usize = 64;
const STACK_DIV_LIMBS: usize = 16;

enum U64Limbs {
    Stack(ArrayVec<u64, STACK_DIV_LIMBS>),
    Heap(Vec<u64>),
}

impl U64Limbs {
    fn from_biguint(value: &BigUint) -> Self {
        let mut digits = value.iter_u32_digits();
        if digits.len().div_ceil(2) > STACK_DIV_LIMBS {
            return U64Limbs::Heap(value.to_u64_digits());
        }
        let mut limbs = ArrayVec::new();
        while let Some(lo) = digits.next() {
            let hi = digits.next().unwrap_or(0);
            limbs.push(u64::from(lo) | (u64::from(hi) << 32));
        }
        U64Limbs::Stack(limbs)
    }

    fn as_slice(&self) -> &[u64] {
        match self {
            U64Limbs::Stack(limbs) => &limbs[..],
            U64Limbs::Heap(limbs) => &limbs[..],
        }
    }
}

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
    let y_digits = U64Limbs::from_biguint(y.magnitude());
    let y_slice = y_digits.as_slice();
    let divisor_len = y_slice.len();
    if divisor_len == 0 {
        return if want_quotient { x / y } else { x % y };
    }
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
    if !want_quotient
        && divisor_len >= 2
        && let Some(rem) = crate::builtins::bigint_mod::rem(x, y)
    {
        return rem;
    }
    let result = if divisor_len == 1 {
        let d = y_slice[0];
        div_rem_by_u64(scratch, x, y, d, want_quotient)
    } else {
        divide_long(scratch, x, y, y_slice, want_quotient)
    };
    scratch.release_large_buffers();
    result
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

fn from_u64_limbs(sign: Sign, limbs: &[u64]) -> BigInt {
    let len = limbs
        .iter()
        .rposition(|&limb| limb != 0)
        .map_or(0, |last| last + 1);
    if len == 0 {
        return BigInt::ZERO;
    }
    if len == 1 {
        return BigInt::from_biguint(sign, BigUint::from(limbs[0]));
    }
    let top = limbs[len - 1];
    let u32_len = len * 2 - usize::from(top <= u64::from(u32::MAX));
    let mut digits = Vec::with_capacity(u32_len);
    for &limb in &limbs[..len - 1] {
        digits.push(limb as u32);
        digits.push((limb >> 32) as u32);
    }
    digits.push(top as u32);
    if top > u64::from(u32::MAX) {
        digits.push((top >> 32) as u32);
    }
    BigInt::new(sign, digits)
}

/// Exact 64x64->128 product `(hi, lo)` split into 32-bit halves so WebAssembly lowers it to four
/// `i64.mul` instructions without calling `__multi3`.
#[inline(always)]
fn mul_wide(a: u64, b: u64) -> (u64, u64) {
    let (a_lo, a_hi) = (a & 0xffff_ffff, a >> 32);
    let (b_lo, b_hi) = (b & 0xffff_ffff, b >> 32);
    let p00 = a_lo * b_lo;
    let p01 = a_lo * b_hi;
    let p10 = a_hi * b_lo;
    let p11 = a_hi * b_hi;
    let mid = (p00 >> 32) + (p01 & 0xffff_ffff) + (p10 & 0xffff_ffff);
    let lo = (p00 & 0xffff_ffff) | (mid << 32);
    let hi = p11 + (p01 >> 32) + (p10 >> 32) + (mid >> 32);
    (hi, lo)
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
fn div_rem_by_u64(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    d: u64,
    want_quotient: bool,
) -> BigInt {
    let x_digits = U64Limbs::from_biguint(x.magnitude());
    let x_slice = x_digits.as_slice();
    let x_len = x_slice.len();
    if x_len <= 1 {
        let a = x_slice.first().copied().unwrap_or(0);
        return if want_quotient {
            from_u64_word(quotient_sign(x, y), a / d)
        } else {
            from_u64_word(x.sign(), a % d)
        };
    }
    let shift = d.leading_zeros();
    let d_norm = d << shift;
    let reciprocal = scratch.u64_reciprocal_for(d_norm);
    let mut stack_quotient = [0u64; STACK_DIV_LIMBS];
    let quotient: &mut [u64] = if !want_quotient {
        &mut stack_quotient[..]
    } else if x_len <= STACK_DIV_LIMBS {
        &mut stack_quotient[..x_len]
    } else {
        scratch.quotient.resize(x_len, 0);
        &mut scratch.quotient[..x_len]
    };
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
        if want_quotient {
            quotient[idx] = q;
        }
        rem = next_rem;
        cur = next;
        idx -= 1;
    }
    let (q0, final_rem) = div_by_reciprocal_u64(rem, cur << shift, d_norm, reciprocal);
    if want_quotient {
        quotient[0] = q0;
        from_u64_limbs(quotient_sign(x, y), &quotient[..x_len])
    } else {
        from_u64_word(x.sign(), final_rem >> shift)
    }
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
    let mut same = scratch.divisor_raw.len() == n;
    if same {
        for (slot, limb) in scratch.divisor_raw.iter().zip(y_digits.iter()) {
            if *slot != *limb {
                same = false;
                break;
            }
        }
    }
    if same {
        return;
    }
    scratch.divisor_raw.clear();
    scratch.divisor_raw.extend_from_slice(y_digits);
    let shift = y_digits[n - 1].leading_zeros();
    scratch.divisor_shift = shift;
    scratch.divisor.resize(n, 0);
    normalize_divisor(&scratch.divisor_raw, shift, &mut scratch.divisor);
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
fn divide_long(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    y_digits: &[u64],
    want_quotient: bool,
) -> BigInt {
    let n = y_digits.len();
    let x_digits = U64Limbs::from_biguint(x.magnitude());
    let x_slice = x_digits.as_slice();
    let x_len = x_slice.len();
    let m = x_len - n;
    let mut stack_divisor = [0u64; STACK_DIV_LIMBS];
    let mut stack_dividend = [0u64; STACK_DIV_LIMBS + 1];
    let mut stack_quotient = [0u64; STACK_DIV_LIMBS];
    let shift;
    let reciprocal;
    let divisor: &[u64];
    let dividend: &mut [u64];
    let quotient: &mut [u64];
    if x_len <= STACK_DIV_LIMBS && n <= STACK_DIV_LIMBS {
        shift = y_digits[n - 1].leading_zeros();
        normalize_divisor(y_digits, shift, &mut stack_divisor[..n]);
        load_dividend_inverted(x_slice, shift, &mut stack_dividend[..x_len + 1]);
        reciprocal = reciprocal_u64(stack_divisor[n - 1]);
        divisor = &stack_divisor[..n];
        dividend = &mut stack_dividend[..x_len + 1];
        quotient = if want_quotient {
            &mut stack_quotient[..=m]
        } else {
            &mut stack_quotient[..]
        };
    } else {
        prepare_divisor(scratch, y_digits, n);
        shift = scratch.divisor_shift;
        reciprocal = scratch.divisor_reciprocal;
        scratch.dividend.resize(x_len + 1, 0);
        load_dividend_inverted(x_slice, shift, &mut scratch.dividend);
        if want_quotient {
            scratch.quotient.resize(m + 1, 0);
        }
        divisor = &scratch.divisor[..n];
        dividend = &mut scratch.dividend[..x_len + 1];
        quotient = if want_quotient {
            &mut scratch.quotient[..=m]
        } else {
            &mut stack_quotient[..]
        };
    }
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
        if want_quotient {
            quotient[j] = q;
        }
    }
    if want_quotient {
        return from_u64_limbs(quotient_sign(x, y), &quotient[..=m]);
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
    from_u64_limbs(x.sign(), rem)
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
