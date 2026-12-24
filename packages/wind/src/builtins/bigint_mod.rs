// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast $O(n)$ reduction modulo pseudo-Mersenne integers $m = 2^b - c$ ($b \ge 128$,
//! $1 \le c < 2^{64}$) over plain 64-bit limb slices without heap scratch or bulk-memory clears.

use arrayvec::ArrayVec;
use crate::bigint::{BigInt, BigUint, Sign};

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

fn pack_u64_limbs<const N: usize>(
    mut digits: impl Iterator<Item = u32>,
) -> Option<ArrayVec<u64, N>> {
    let mut limbs = ArrayVec::new();
    while let Some(lo) = digits.next() {
        let hi = digits.next().unwrap_or(0);
        limbs.try_push(u64::from(lo) | (u64::from(hi) << 32)).ok()?;
    }
    Some(limbs)
}

/// Computes `x % y` via pseudo-Mersenne folding when `|y| = 2^b - c` ($b \ge 128$,
/// $1 \le c < 2^{64}$) and `|x| < 2^(2b)`; exits on a single top-limb bit check otherwise.
#[inline(never)]
pub(crate) fn rem(x: &BigInt, y: &BigInt) -> Option<BigInt> {
    let y_buf = pack_u64_limbs::<MAX_MODULUS_LIMBS>(y.magnitude().iter_u32_digits())?;
    let n = y_buf.len();
    if !(2..=MAX_MODULUS_LIMBS).contains(&n) {
        return None;
    }
    let top = y_buf[n - 1];
    if top & top.wrapping_add(1) != 0 {
        return None;
    }
    let x_buf = pack_u64_limbs::<{ MAX_MODULUS_LIMBS * 2 }>(x.magnitude().iter_u32_digits())?;
    if x_buf.len() > 2 * n {
        return None;
    }
    let mut out = ArrayVec::<u64, MAX_MODULUS_LIMBS>::new();
    if !reduce_slices(&x_buf, &y_buf, &mut out) {
        return None;
    }
    Some(from_u64_limbs(x.sign(), &out))
}

#[cfg(test)]
mod tests {
    use super::*;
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
                bigint_div::rem(&mut scratch, &x, &y),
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
}
