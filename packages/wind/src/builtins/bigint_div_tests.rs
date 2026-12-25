// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
