// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! BigInt long division with reusable scratch buffers.

use num_bigint::{BigInt, Sign};

const MAX_CACHED_LIMBS: usize = 4096;
const MAX_DIVISOR_LIMBS: usize = 64;

/// Buffers for long division, kept between calls so that a division allocates only its result.
#[derive(Clone, Default)]
pub(crate) struct DivisionScratch {
    dividend: Vec<u32>,
    divisor: Vec<u32>,
    quotient: Vec<u32>,
}

impl DivisionScratch {
    fn release_large_buffers(&mut self) {
        for buffer in [&mut self.dividend, &mut self.divisor, &mut self.quotient] {
            if buffer.capacity() > MAX_CACHED_LIMBS {
                *buffer = Vec::new();
            }
        }
    }
}

fn copy_shifted(source: impl Iterator<Item = u32>, shift: u32, out: &mut Vec<u32>) -> u32 {
    out.clear();
    if shift == 0 {
        out.extend(source);
        return 0;
    }
    let mut carry = 0;
    for limb in source {
        out.push((limb << shift) | carry);
        carry = limb >> (32 - shift);
    }
    carry
}

pub(crate) fn rem(scratch: &mut DivisionScratch, x: &BigInt, y: &BigInt) -> BigInt {
    let divisor_len = y.magnitude().iter_u32_digits().len();
    if divisor_len <= 1 || divisor_len > MAX_DIVISOR_LIMBS {
        return x % y;
    }
    if x.magnitude() < y.magnitude() {
        return x.clone();
    }
    let result = divide::<false>(scratch, x, y, divisor_len);
    scratch.release_large_buffers();
    result
}

pub(crate) fn div(scratch: &mut DivisionScratch, x: &BigInt, y: &BigInt) -> BigInt {
    let divisor_len = y.magnitude().iter_u32_digits().len();
    if divisor_len <= 1 || divisor_len > MAX_DIVISOR_LIMBS {
        return x / y;
    }
    if x.magnitude() < y.magnitude() {
        return BigInt::ZERO;
    }
    let result = divide::<true>(scratch, x, y, divisor_len);
    scratch.release_large_buffers();
    result
}

/// Möller and Granlund, "Improved division by invariant integers", algorithm 4.
/// Divides the two-limb value `(u1, u0)` by a normalized `d`, with `u1 < d`,
/// using the precomputed reciprocal `v = (u64::MAX / d) - (1 << 32)`.
fn div_by_reciprocal(u1: u32, u0: u32, d: u32, v: u64) -> (u32, u32) {
    let q = v
        .wrapping_mul(u64::from(u1))
        .wrapping_add((u64::from(u1) << 32) | u64::from(u0));
    let (mut q1, q0) = (((q >> 32) as u32).wrapping_add(1), q as u32);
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

fn divide<const QUOTIENT: bool>(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
    n: usize,
) -> BigInt {
    let shift = y
        .magnitude()
        .iter_u32_digits()
        .next_back()
        .map_or(0, u32::leading_zeros);
    let DivisionScratch {
        dividend,
        divisor,
        quotient,
    } = scratch;
    copy_shifted(y.magnitude().iter_u32_digits(), shift, divisor);
    let extra_top = copy_shifted(x.magnitude().iter_u32_digits(), shift, dividend);
    dividend.push(extra_top);
    let m = dividend.len() - divisor.len() - 1;
    let d_top = divisor[n - 1];
    let d_next = divisor[n - 2];
    let reciprocal = (u64::MAX / u64::from(d_top)) - (1u64 << 32);
    if QUOTIENT {
        quotient.clear();
        quotient.resize(m + 1, 0);
    }
    for j in (0..=m).rev() {
        let window = &mut dividend[j..=j + n];
        let u1 = window[n];
        let u0 = window[n - 1];
        let w2 = window[n - 2];
        let (mut q, mut r) = if u1 < d_top {
            let (q, r) = div_by_reciprocal(u1, u0, d_top, reciprocal);
            (q, u64::from(r))
        } else {
            let numerator = (u64::from(u1) << 32) | u64::from(u0);
            (u32::MAX, numerator - u64::from(u32::MAX) * u64::from(d_top))
        };
        while r <= u64::from(u32::MAX)
            && ((r << 32) | u64::from(w2)) < u64::from(q) * u64::from(d_next)
        {
            q -= 1;
            r += u64::from(d_top);
        }
        let (top, lower) = window.split_last_mut().expect("window has a top limb");
        let mut borrow = 0u64;
        for (slot, &digit) in lower.iter_mut().zip(divisor.iter()) {
            let product = u64::from(q) * u64::from(digit) + borrow;
            let (new_digit, carried) = slot.overflowing_sub(product as u32);
            *slot = new_digit;
            borrow = (product >> 32) + u64::from(carried);
        }
        if u64::from(*top) < borrow {
            q -= 1;
            let mut carry = 0u64;
            for (slot, &digit) in lower.iter_mut().zip(divisor.iter()) {
                let sum = u64::from(*slot) + u64::from(digit) + carry;
                *slot = sum as u32;
                carry = sum >> 32;
            }
            debug_assert_eq!(borrow - carry, u64::from(*top));
        }
        if QUOTIENT {
            quotient[j] = q;
        }
    }
    if QUOTIENT {
        let sign = if x.sign() == y.sign() {
            Sign::Plus
        } else {
            Sign::Minus
        };
        BigInt::new(sign, quotient[..m + 1].to_vec())
    } else {
        let low = &dividend[..n];
        let mut limbs = Vec::with_capacity(n);
        if shift == 0 {
            limbs.extend_from_slice(low);
        } else {
            for (i, &limb) in low.iter().enumerate() {
                let next = low.get(i + 1).copied().unwrap_or(0);
                limbs.push((limb >> shift) | (next << (32 - shift)));
            }
        }
        BigInt::new(x.sign(), limbs)
    }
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

        fn limb(&mut self) -> u32 {
            match self.next() % 6 {
                0 => self.next() as u32,
                1 => 0,
                2 => 1,
                3 => u32::MAX,
                4 => 1 << 31,
                _ => (1 << 31) - 1,
            }
        }
    }

    fn check_division_pair(
        rng: &mut XorShift,
        scratch: &mut DivisionScratch,
        dividend_limbs: usize,
        divisor_limbs: usize,
        signs: &[Sign; 2],
        pairs: &mut usize,
    ) {
        for &x_sign in signs {
            for &y_sign in signs {
                let x_digits: Vec<u32> = (0..dividend_limbs).map(|_| rng.limb()).collect();
                let mut y_digits: Vec<u32> = (0..divisor_limbs).map(|_| rng.limb()).collect();
                if y_digits.iter().all(|&digit| digit == 0) {
                    y_digits[0] = 1;
                }
                let x = BigInt::new(x_sign, x_digits);
                let y = BigInt::new(y_sign, y_digits);
                assert_eq!(rem(scratch, &x, &y), &x % &y, "rem {x} % {y}");
                assert_eq!(div(scratch, &x, &y), &x / &y, "div {x} / {y}");
                *pairs += 1;
            }
        }
    }

    #[test]
    fn division_matches_num_bigint() {
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        let mut scratch = DivisionScratch::default();
        let signs = [Sign::Plus, Sign::Minus];
        let mut pairs = 0usize;
        for _ in 0..2 {
            for dividend_limbs in 1..=70 {
                for divisor_limbs in 1..=66 {
                    check_division_pair(
                        &mut rng,
                        &mut scratch,
                        dividend_limbs,
                        divisor_limbs,
                        &signs,
                        &mut pairs,
                    );
                }
            }
        }
        assert!(pairs >= 20_000, "only {pairs} pairs");
    }

    #[test]
    fn reciprocal_division_matches_hardware() {
        let mut rng = XorShift(0x243f_6a88_85a3_08d3);
        let mut checked = 0usize;
        while checked < 100_000 {
            let d = loop {
                let candidate = rng.limb();
                if candidate >= 1 << 31 {
                    break candidate;
                }
            };
            let u1 = loop {
                let candidate = rng.limb();
                if candidate < d {
                    break candidate;
                }
            };
            let u0 = rng.limb();
            let v = (u64::MAX / u64::from(d)) - (1u64 << 32);
            let numerator = (u64::from(u1) << 32) | u64::from(u0);
            let expected = (
                (numerator / u64::from(d)) as u32,
                (numerator % u64::from(d)) as u32,
            );
            assert_eq!(div_by_reciprocal(u1, u0, d, v), expected);
            checked += 1;
        }
    }
}
