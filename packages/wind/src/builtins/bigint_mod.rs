// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast $O(n)$ reduction modulo pseudo-Mersenne integers $m = 2^b - c$ ($b \ge 128$,
//! $1 \le c < 2^{64}$) over plain 64-bit limb slices without heap scratch or bulk-memory clears.

use arrayvec::ArrayVec;
use crate::bigint::{BigInt, BigUint, Sign, mul_wide};

const MAX_MODULUS_LIMBS: usize = 10;

#[derive(Clone, Copy)]
struct PseudoMersenne {
    n: usize,
    shift: u32,
    top_mask: u64,
    c: u64,
    m0: u64,
    bits: usize,
}

impl PseudoMersenne {
    fn detect(modulus: &[u64]) -> Option<Self> {
        let n = modulus.len();
        if !(2..=MAX_MODULUS_LIMBS).contains(&n) || modulus[0] == 0 {
            return None;
        }
        let top = modulus[n - 1];
        if top == 0 || top & top.wrapping_add(1) != 0 {
            return None;
        }
        let shift = top.leading_zeros();
        let bits = 64 * n - (shift as usize);
        if bits < 128 {
            return None;
        }
        let top_mask = u64::MAX >> shift;
        for &limb in &modulus[1..n - 1] {
            if limb != u64::MAX {
                return None;
            }
        }
        Some(Self {
            n,
            shift,
            top_mask,
            c: 0u64.wrapping_sub(modulus[0]),
            m0: modulus[0],
            bits,
        })
    }
}

fn fold_high_limbs(x: &[u64], pm: PseudoMersenne, r: &mut ArrayVec<u64, MAX_MODULUS_LIMBS>) -> u64 {
    r.clear();
    for i in 0..pm.n {
        r.push(x.get(i).copied().unwrap_or(0));
    }
    r[pm.n - 1] &= pm.top_mask;
    let mut carry = 0u64;
    if pm.shift == 0 {
        for (i, slot) in r.iter_mut().enumerate() {
            let hi = x.get(pm.n + i).copied().unwrap_or(0);
            let (p_hi, p_lo) = mul_wide(hi, pm.c);
            let (s1, c1) = slot.overflowing_add(p_lo);
            let (s2, c2) = s1.overflowing_add(carry);
            *slot = s2;
            carry = p_hi + u64::from(c1) + u64::from(c2);
        }
        return carry;
    }
    let rshift = 64 - pm.shift;
    for (i, slot) in r.iter_mut().enumerate() {
        let lo_part = x.get(pm.n - 1 + i).copied().unwrap_or(0);
        let hi_part = x.get(pm.n + i).copied().unwrap_or(0);
        let hi = (lo_part >> rshift) | (hi_part << pm.shift);
        let (p_hi, p_lo) = mul_wide(hi, pm.c);
        let (s1, c1) = slot.overflowing_add(p_lo);
        let (s2, c2) = s1.overflowing_add(carry);
        *slot = s2;
        carry = p_hi + u64::from(c1) + u64::from(c2);
    }
    let top_bits = (r[pm.n - 1] >> rshift) | (carry << pm.shift);
    r[pm.n - 1] &= pm.top_mask;
    top_bits
}

fn add_u128_and_wrap(pm: PseudoMersenne, r: &mut [u64], hi: u64, lo: u64) {
    let (s0, c0) = r[0].overflowing_add(lo);
    r[0] = s0;
    let (s1, c1) = r[1].overflowing_add(hi);
    let (s1b, c2) = s1.overflowing_add(u64::from(c0));
    r[1] = s1b;
    let mut carry = u64::from(c1) + u64::from(c2);
    for slot in &mut r[2..pm.n] {
        if carry == 0 {
            break;
        }
        let (sum, wrapped) = slot.overflowing_add(carry);
        *slot = sum;
        carry = u64::from(wrapped);
    }
    let t2 = if pm.shift == 0 {
        carry
    } else {
        let rshift = 64 - pm.shift;
        let overflow = (r[pm.n - 1] >> rshift) | (carry << pm.shift);
        r[pm.n - 1] &= pm.top_mask;
        overflow
    };
    if t2 == 0 {
        return;
    }
    let mut carry = pm.c;
    for slot in &mut r[..pm.n] {
        if carry == 0 {
            break;
        }
        let (sum, wrapped) = slot.overflowing_add(carry);
        *slot = sum;
        carry = u64::from(wrapped);
    }
}

/// Reduces `x` modulo a pseudo-Mersenne `modulus` ($2^b - c$) into `out` when `x < 2^(2b)`.
/// Returns `false` if `modulus` is not pseudo-Mersenne or `x` exceeds `2b` bits.
pub(crate) fn reduce_slices(
    x: &[u64],
    modulus: &[u64],
    out: &mut ArrayVec<u64, MAX_MODULUS_LIMBS>,
) -> bool {
    let Some(pm) = PseudoMersenne::detect(modulus) else {
        return false;
    };
    let x_len = x
        .iter()
        .rposition(|&limb| limb != 0)
        .map_or(0, |last| last + 1);
    let x = &x[..x_len];
    let x_bits = x.last().map_or(0, |&top| {
        (x.len() - 1) * 64 + (64 - top.leading_zeros() as usize)
    });
    if x_bits > 2 * pm.bits {
        return false;
    }
    let t1 = fold_high_limbs(x, pm, out);
    let (p_hi, p_lo) = mul_wide(t1, pm.c);
    add_u128_and_wrap(pm, out, p_hi, p_lo);
    if out[pm.n - 1] == pm.top_mask
        && out[0] >= pm.m0
        && out[1..pm.n - 1].iter().all(|&limb| limb == u64::MAX)
    {
        // Since `out < 2^b` and every limb above 0 matches `modulus`, all upper limbs cancel.
        // Only the low limb difference remains.
        let low = out[0] - pm.m0;
        out.clear();
        if low != 0 {
            out.push(low);
        }
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    true
}

// Unrolls 4-limb pseudo-Mersenne reduction into scalar registers without ArrayVec
// loops or per-limb bounds checks for 255/256-bit elliptic-curve moduli.
fn rem_slices_4(
    x_sign: Sign,
    x_buf: &[u64],
    y: [u64; 4],
) -> Result<Option<BigInt>, crate::bigint::BigIntOverflow> {
    let m0 = y[0];
    let top = y[3];
    if m0 == 0 || y[1] != u64::MAX || y[2] != u64::MAX || top == 0 || top & top.wrapping_add(1) != 0
    {
        return Ok(None);
    }
    let x_len = x_buf
        .iter()
        .rposition(|&limb| limb != 0)
        .map_or(0, |last| last + 1);
    if x_len == 0 {
        return Ok(Some(BigInt::ZERO));
    }
    let shift = top.leading_zeros();
    if shift != 0 {
        let bits = 256 - shift as usize;
        let x_bits = (x_len - 1) * 64 + (64 - x_buf[x_len - 1].leading_zeros() as usize);
        if x_bits > 2 * bits {
            return Ok(None);
        }
    }
    let c = 0u64.wrapping_sub(m0);
    let x0 = x_buf[0];
    let x1 = if x_len > 1 { x_buf[1] } else { 0 };
    let x2 = if x_len > 2 { x_buf[2] } else { 0 };
    let x3 = if x_len > 3 { x_buf[3] } else { 0 };
    let x4 = if x_len > 4 { x_buf[4] } else { 0 };
    let x5 = if x_len > 5 { x_buf[5] } else { 0 };
    let x6 = if x_len > 6 { x_buf[6] } else { 0 };
    let x7 = if x_len > 7 { x_buf[7] } else { 0 };
    let (r0, r1, r2, r3, top_mask) = if shift == 0 {
        let (p0_hi, p0_lo) = mul_wide(x4, c);
        let (r0, c0) = x0.overflowing_add(p0_lo);
        let carry = p0_hi + u64::from(c0);
        let (p1_hi, p1_lo) = mul_wide(x5, c);
        let (s1, c1a) = x1.overflowing_add(p1_lo);
        let (r1, c1b) = s1.overflowing_add(carry);
        let carry = p1_hi + u64::from(c1a) + u64::from(c1b);
        let (p2_hi, p2_lo) = mul_wide(x6, c);
        let (s2, c2a) = x2.overflowing_add(p2_lo);
        let (r2, c2b) = s2.overflowing_add(carry);
        let carry = p2_hi + u64::from(c2a) + u64::from(c2b);
        let (p3_hi, p3_lo) = mul_wide(x7, c);
        let (s3, c3a) = x3.overflowing_add(p3_lo);
        let (r3, c3b) = s3.overflowing_add(carry);
        let t1 = p3_hi + u64::from(c3a) + u64::from(c3b);
        let (q_hi, q_lo) = mul_wide(t1, c);
        let (r0, c0) = r0.overflowing_add(q_lo);
        let (s1, c1a) = r1.overflowing_add(q_hi);
        let (r1, c1b) = s1.overflowing_add(u64::from(c0));
        let (r2, c2) = r2.overflowing_add(u64::from(c1a) + u64::from(c1b));
        let (r3, c3) = r3.overflowing_add(u64::from(c2));
        let (mut r0, mut r1, mut r2, mut r3) = (r0, r1, r2, r3);
        if c3 {
            let (s0, k0) = r0.overflowing_add(c);
            r0 = s0;
            let (s1, k1) = r1.overflowing_add(u64::from(k0));
            r1 = s1;
            let (s2, k2) = r2.overflowing_add(u64::from(k1));
            r2 = s2;
            r3 = r3.wrapping_add(u64::from(k2));
        }
        (r0, r1, r2, r3, u64::MAX)
    } else {
        let rshift = 64 - shift;
        let top_mask = u64::MAX >> shift;
        let h0 = (x3 >> rshift) | (x4 << shift);
        let h1 = (x4 >> rshift) | (x5 << shift);
        let h2 = (x5 >> rshift) | (x6 << shift);
        let h3 = (x6 >> rshift) | (x7 << shift);
        let (p0_hi, p0_lo) = mul_wide(h0, c);
        let (r0, c0) = x0.overflowing_add(p0_lo);
        let carry = p0_hi + u64::from(c0);
        let (p1_hi, p1_lo) = mul_wide(h1, c);
        let (s1, c1a) = x1.overflowing_add(p1_lo);
        let (r1, c1b) = s1.overflowing_add(carry);
        let carry = p1_hi + u64::from(c1a) + u64::from(c1b);
        let (p2_hi, p2_lo) = mul_wide(h2, c);
        let (s2, c2a) = x2.overflowing_add(p2_lo);
        let (r2, c2b) = s2.overflowing_add(carry);
        let carry = p2_hi + u64::from(c2a) + u64::from(c2b);
        let (p3_hi, p3_lo) = mul_wide(h3, c);
        let (s3, c3a) = (x3 & top_mask).overflowing_add(p3_lo);
        let (r3, c3b) = s3.overflowing_add(carry);
        let carry = p3_hi + u64::from(c3a) + u64::from(c3b);
        let t1 = (r3 >> rshift) | (carry << shift);
        let r3 = r3 & top_mask;
        let (q_hi, q_lo) = mul_wide(t1, c);
        let (r0, c0) = r0.overflowing_add(q_lo);
        let (s1, c1a) = r1.overflowing_add(q_hi);
        let (r1, c1b) = s1.overflowing_add(u64::from(c0));
        let (r2, c2) = r2.overflowing_add(u64::from(c1a) + u64::from(c1b));
        let (r3, c3) = r3.overflowing_add(u64::from(c2));
        let t2 = (r3 >> rshift) | (u64::from(c3) << shift);
        let (mut r0, mut r1, mut r2, mut r3) = (r0, r1, r2, r3 & top_mask);
        if t2 != 0 {
            debug_assert_eq!(t2, 1);
            let (s0, k0) = r0.overflowing_add(c);
            r0 = s0;
            let (s1, k1) = r1.overflowing_add(u64::from(k0));
            r1 = s1;
            let (s2, k2) = r2.overflowing_add(u64::from(k1));
            r2 = s2;
            r3 = r3.wrapping_add(u64::from(k2));
        }
        (r0, r1, r2, r3, top_mask)
    };
    if r3 == top_mask && r2 == u64::MAX && r1 == u64::MAX && r0 >= m0 {
        let low = r0 - m0;
        return Ok(Some(if low == 0 {
            BigInt::ZERO
        } else {
            BigInt::from_biguint(x_sign, BigUint::from(low))
        }));
    }
    #[cfg(target_pointer_width = "64")]
    {
        Ok(Some(BigInt::from_inline_limbs(
            x_sign,
            [r0, r1, r2, r3, 0, 0],
        )))
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
        Ok(Some(BigInt::try_from_u64_slice(x_sign, &[r0, r1, r2, r3])?))
    }
}

#[inline(never)]
pub(crate) fn rem_slices(
    x_sign: Sign,
    x_buf: &[u64],
    y_buf: &[u64],
) -> Result<Option<BigInt>, crate::bigint::BigIntOverflow> {
    if x_buf.len() > 2 * y_buf.len() {
        return Ok(None);
    }
    if y_buf.len() == 4 {
        return rem_slices_4(x_sign, x_buf, [y_buf[0], y_buf[1], y_buf[2], y_buf[3]]);
    }
    let mut out = ArrayVec::<u64, MAX_MODULUS_LIMBS>::new();
    if !reduce_slices(x_buf, y_buf, &mut out) {
        return Ok(None);
    }
    Ok(Some(BigInt::try_from_u64_slice(x_sign, &out)?))
}

/// Computes `x % y` via pseudo-Mersenne folding when `|y| = 2^b - c` ($b \ge 128$,
/// $1 \le c < 2^{64}$) and `|x| < 2^(2b)`; exits on a single top-limb bit check otherwise.
#[cfg(test)]
#[inline(never)]
pub(crate) fn rem(x: &BigInt, y: &BigInt) -> Option<BigInt> {
    let y_buf = y.magnitude().multi_limbs()?;
    let n = y_buf.len();
    if !(2..=MAX_MODULUS_LIMBS).contains(&n) {
        return None;
    }
    let top = y_buf[n - 1];
    if top & top.wrapping_add(1) != 0 {
        return None;
    }
    x.magnitude().with_u64_limbs(|x_buf| {
        if x_buf.len() > 2 * n {
            return None;
        }
        let mut out = ArrayVec::<u64, MAX_MODULUS_LIMBS>::new();
        if !reduce_slices(x_buf, y_buf, &mut out) {
            return None;
        }
        BigInt::try_from_u64_slice(x.sign(), &out).ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{vec, vec::Vec};
    use crate::bigint::{BigUint, Sign};
    use crate::builtins::bigint_div::{self, DivisionScratch};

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
            match self.next() % 7 {
                0 | 1 => self.next(),
                2 => 0,
                3 => 1,
                4 => (1u64 << 63) - 1,
                5 => 1u64 << 63,
                _ => u64::MAX,
            }
        }
    }

    fn biguint_from_u64(limbs: &[u64]) -> BigUint {
        let mut digits = Vec::with_capacity(limbs.len() * 2);
        for &limb in limbs {
            digits.push(limb as u32);
            digits.push((limb >> 32) as u32);
        }
        BigUint::new(digits)
    }

    fn check_rem_all_signs(x_mag: &BigUint, y_mag: &BigUint, expect_hit: bool) {
        let mut scratch = DivisionScratch::default();
        for (x_sign, y_sign) in [
            (Sign::Plus, Sign::Plus),
            (Sign::Plus, Sign::Minus),
            (Sign::Minus, Sign::Plus),
            (Sign::Minus, Sign::Minus),
        ] {
            let x = BigInt::from_biguint(x_sign, x_mag.clone());
            let y = BigInt::from_biguint(y_sign, y_mag.clone());
            let expected = &x % &y;
            let got = rem(&x, &y);
            assert_eq!(got.is_some(), expect_hit, "hit mismatch for {x} % {y}");
            if let Some(value) = got {
                assert_eq!(value, expected, "bigint_mod::rem mismatch for {x} % {y}");
            }
            assert_eq!(
                bigint_div::try_rem(&mut scratch, &x, &y).unwrap(),
                expected,
                "bigint_div::rem mismatch for {x} % {y}"
            );
        }
    }

    fn pseudo_mersenne_cases() -> [(BigUint, usize); 7] {
        [
            ((BigUint::from(1u64) << 128u32) - &BigUint::ONE, 128),
            (
                (BigUint::from(1u64) << 128u32) - BigUint::from(u64::MAX),
                128,
            ),
            (
                (BigUint::from(1u64) << 129u32) - BigUint::from(u64::MAX),
                129,
            ),
            ((BigUint::from(1u64) << 130u32) - BigUint::from(5u64), 130),
            ((BigUint::from(1u64) << 255u32) - BigUint::from(19u64), 255),
            (
                (BigUint::from(1u64) << 256u32) - BigUint::from((1u64 << 32) + 977),
                256,
            ),
            ((BigUint::from(1u64) << 521u32) - &BigUint::ONE, 521),
        ]
    }

    #[test]
    fn pseudo_mersenne_edges_match_bigint() {
        for (m, bits) in pseudo_mersenne_cases() {
            let pow_b = BigUint::from(1u64) << bits;
            let max_x = (BigUint::from(1u64) << (2 * bits)) - &BigUint::ONE;
            let max_mult = (&max_x / &m) * &m;
            let edges = [
                BigUint::ZERO,
                BigUint::from(1u64),
                &m - &BigUint::ONE,
                m.clone(),
                &m + &BigUint::ONE,
                (&m << 1u32) - &BigUint::ONE,
                &m << 1u32,
                &pow_b - &BigUint::ONE,
                pow_b.clone(),
                &pow_b + &BigUint::ONE,
                (&m - &BigUint::ONE) * (&m - &BigUint::ONE),
                &max_mult - &BigUint::ONE,
                max_mult,
                max_x,
            ];
            for x in &edges {
                check_rem_all_signs(x, &m, true);
            }
            let too_wide = BigUint::from(1u64) << (2 * bits);
            check_rem_all_signs(&too_wide, &m, false);
        }
    }

    #[test]
    fn non_pseudo_mersenne_and_slice_guards_reject_cleanly() {
        let rejected = [
            BigUint::from(10u64),
            BigUint::from(u64::MAX),
            (BigUint::from(1u64) << 65u32) - &BigUint::ONE,
            (BigUint::from(1u64) << 127u32) - &BigUint::ONE,
            (BigUint::from(1u64) << 256u32) - (BigUint::from(1u64) << 64u32),
            biguint_from_u64(&[u64::MAX - 18, u64::MAX - 1, u64::MAX, (1u64 << 63) - 1]),
            biguint_from_u64(&[1, 2, 3, 0x1a01_11ea_397f_e69a]),
            (BigUint::from(1u64) << 704u32) - &BigUint::ONE,
        ];
        for m in &rejected {
            let x = (m * BigUint::from(3u64)) + BigUint::from(7u64);
            check_rem_all_signs(&x, m, false);
        }
        let mut out = ArrayVec::<u64, MAX_MODULUS_LIMBS>::new();
        assert!(!reduce_slices(&[5], &[], &mut out));
        assert!(!reduce_slices(&[5], &[1, 0], &mut out));
        let m128 = [u64::MAX, u64::MAX];
        assert!(reduce_slices(&[], &m128, &mut out));
        assert!(out.is_empty());
        assert!(reduce_slices(&[5, 0, 0], &m128, &mut out));
        assert_eq!(out.as_slice(), &[5]);
    }

    fn random_below_2b(rng: &mut XorShift, bits: usize) -> BigUint {
        let max_bits = 2 * bits;
        let limbs = max_bits.div_ceil(64);
        let mut words = Vec::with_capacity(limbs);
        for _ in 0..limbs {
            words.push(rng.limb());
        }
        let rem_bits = max_bits % 64;
        if rem_bits != 0 {
            let mask = (1u64 << rem_bits) - 1;
            words[limbs - 1] &= mask;
        }
        biguint_from_u64(&words)
    }

    #[test]
    fn random_pairs_match_bigint() {
        let mut rng = XorShift(0x517c_c1b7_2722_0a95);
        for (m, bits) in pseudo_mersenne_cases() {
            for _ in 0..400 {
                let x = random_below_2b(&mut rng, bits);
                check_rem_all_signs(&x, &m, true);
            }
        }
    }

    #[test]
    fn rem_slices_4_matches_bigint_across_shifts_and_edges() {
        let moduli = [
            (
                biguint_from_u64(&[0xffff_fffe_ffff_fc2f, u64::MAX, u64::MAX, u64::MAX]),
                0u32,
            ),
            (biguint_from_u64(&[u64::MAX; 4]), 0),
            (biguint_from_u64(&[1, u64::MAX, u64::MAX, u64::MAX]), 0),
            (
                biguint_from_u64(&[
                    0xffff_ffff_ffff_ffed,
                    u64::MAX,
                    u64::MAX,
                    0x7fff_ffff_ffff_ffff,
                ]),
                1,
            ),
            (
                biguint_from_u64(&[1, u64::MAX, u64::MAX, 0x7fff_ffff_ffff_ffff]),
                1,
            ),
            (
                biguint_from_u64(&[0xffff_ffff_ffff_fffb, u64::MAX, u64::MAX, 0x1_ffff_ffff]),
                31,
            ),
        ];
        let mut rng = XorShift(0x3c6e_f372_fe94_f82b);
        for (m, shift) in &moduli {
            let m_limbs = m.to_u64_digits();
            assert_eq!(m_limbs.len(), 4);
            let bits = 256 - *shift as usize;
            let m_bi = BigInt::from_biguint(Sign::Plus, m.clone());
            let max_x = (BigUint::from(1u64) << (2 * bits)) - &BigUint::ONE;
            let mut xs: Vec<BigUint> = vec![
                BigUint::ZERO,
                m.clone(),
                m - &BigUint::ONE,
                m + &BigUint::ONE,
                max_x,
            ];
            for _ in 0..100 {
                xs.push(random_below_2b(&mut rng, bits));
            }
            for x_mag in &xs {
                let x_limbs = x_mag.to_u64_digits();
                for sign in [Sign::Plus, Sign::Minus, Sign::Zero] {
                    let x_bi = BigInt::from_biguint(sign, x_mag.clone());
                    let expected = &x_bi % &m_bi;
                    let got = rem_slices(sign, &x_limbs, &m_limbs)
                        .unwrap()
                        .expect("rem_slices_4 hit");
                    assert_eq!(got, expected, "m={m} shift={shift} x={x_mag} sign={sign:?}");
                }
            }
            let edge_slices: &[&[u64]] = &[&[], &[0, 0, 0, 0], &[42, 0, 0, 0, 0]];
            for &slice in edge_slices {
                for sign in [Sign::Plus, Sign::Minus, Sign::Zero] {
                    let x_bi = BigInt::from_biguint(sign, biguint_from_u64(slice));
                    let expected = &x_bi % &m_bi;
                    let got = rem_slices(sign, slice, &m_limbs)
                        .unwrap()
                        .expect("rem_slices_4 edge hit");
                    assert_eq!(
                        got, expected,
                        "m={m} shift={shift} slice={slice:?} sign={sign:?}"
                    );
                }
            }
            if *shift > 0 {
                let too_wide = BigUint::from(1u64) << (2 * bits);
                let x_limbs = too_wide.to_u64_digits();
                assert_eq!(
                    rem_slices(Sign::Plus, &x_limbs, &m_limbs).unwrap(),
                    None,
                    "m={m} shift={shift} too wide"
                );
            }
        }
        let bad_m = [1u64, 2, u64::MAX, u64::MAX];
        assert_eq!(rem_slices(Sign::Plus, &[5], &bad_m).unwrap(), None);
    }
}
