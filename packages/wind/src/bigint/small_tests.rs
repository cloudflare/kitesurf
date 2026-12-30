// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::cmp::Ordering;
use alloc::vec;
use alloc::vec::Vec;

use super::*;

fn from_limbs(sign: Sign, limbs: &[u64]) -> BigInt {
    BigInt::from_u64_slice(sign, limbs)
}

fn check_canonical(v: &BigInt) {
    if v.is_zero() {
        assert_eq!(v.sign(), Sign::Zero);
        assert!(v.magnitude().heap_limbs().is_none());
    }
    if let Some(limbs) = v.magnitude().heap_limbs() {
        assert!(limbs.len() >= 2);
        assert_ne!(*limbs.last().unwrap(), 0);
    }
    if v.magnitude().to_u64().is_some() {
        assert!(v.magnitude().heap_limbs().is_none());
    }
}

#[test]
fn small_add_sub_mul_match_checked_across_limb_shapes() {
    let magnitudes: &[&[u64]] = &[
        &[1],
        &[2],
        &[u32::MAX as u64],
        &[1 << 32],
        &[u64::MAX],
        &[0, 1],
        &[u64::MAX, u64::MAX],
        &[0, 0, 1],
        &[1, 0, u64::MAX],
        &[u64::MAX, u64::MAX, u64::MAX],
        &[0, 0, 0, 1],
        &[1, 0, 0, u64::MAX],
        &[0, u64::MAX, 0, u64::MAX],
        &[u64::MAX - 18, u64::MAX, u64::MAX, (1u64 << 63) - 1],
        &[u64::MAX; 4],
        &[0, 0, 0, 0, 1],
        &[1, 0, 0, 0, u64::MAX],
        &[0, 0, 0, 0, 0, 1],
        &[
            u64::MAX - 18,
            u64::MAX,
            0,
            u64::MAX,
            u64::MAX,
            (1u64 << 61) - 1,
        ],
        &[u64::MAX; 6],
    ];
    let mut values = vec![BigInt::ZERO];
    for limbs in magnitudes {
        values.push(from_limbs(Sign::Plus, limbs));
        values.push(from_limbs(Sign::Minus, limbs));
    }
    for a in &values {
        for b in &values {
            let add = a.try_add_small(b).expect("small add");
            assert_eq!(add, a.checked_add(b).unwrap());
            check_canonical(&add);
            let sub = a.try_sub_small(b).expect("small sub");
            assert_eq!(sub, a.checked_sub(b).unwrap());
            check_canonical(&sub);
            let mul = a.try_mul_small(b).expect("small mul");
            assert_eq!(mul, a.checked_mul(b).unwrap());
            check_canonical(&mul);
            assert_eq!(a.cmp_fast(b), a.cmp(b));
            assert_eq!(a.eq_fast(b), a == b);
        }
        let sqr = a.try_mul_small(a).expect("small sqr");
        assert_eq!(sqr, a.checked_mul(a).unwrap());
        check_canonical(&sqr);
        assert_eq!(a.is_one(), a == &BigInt::ONE);
    }
}

#[test]
fn small_sub_i32_and_cmp_i32_cover_boundaries() {
    let steps = [i32::MIN, -2147483647, -42, -1, 0, 1, 42, 2147483647];
    let magnitudes: &[&[u64]] = &[
        &[1],
        &[(1u64 << 31) - 1],
        &[1u64 << 31],
        &[(1u64 << 31) + 1],
        &[u64::MAX],
        &[0, 1],
        &[u64::MAX, u64::MAX],
        &[u64::MAX; 4],
    ];
    let mut values = vec![BigInt::ZERO];
    for limbs in magnitudes {
        values.push(from_limbs(Sign::Plus, limbs));
        values.push(from_limbs(Sign::Minus, limbs));
    }
    for a in &values {
        for step in steps {
            let res = a.try_sub_i32_small(step).expect("small sub_i32");
            assert_eq!(res, a.checked_sub(&BigInt::from(step)).unwrap());
            check_canonical(&res);
            assert_eq!(a.cmp_i32(step), a.cmp(&BigInt::from(step)));
        }
    }
}

#[test]
fn seven_limb_operands_fall_back_for_arith_and_compare_exact() {
    let big7 = from_limbs(Sign::Plus, &[1, 0, 0, 0, 0, 0, 1]);
    let big7_neg = from_limbs(Sign::Minus, &[1, 0, 0, 0, 0, 0, 1]);
    let big7_hi = from_limbs(Sign::Plus, &[1, 0, 0, 0, 0, 0, 2]);
    let one = BigInt::ONE;
    assert!(big7.try_add_small(&one).is_none());
    assert!(one.try_add_small(&big7).is_none());
    assert!(big7.try_sub_small(&one).is_none());
    assert!(big7.try_mul_small(&BigInt::from(2)).is_none());
    assert!(big7.try_mul_small(&big7).is_none());
    assert!(big7.try_sub_i32_small(1).is_none());
    assert_eq!(big7.try_sub_i32_small(0), Some(big7.clone()));
    assert_eq!(big7.cmp_fast(&big7_hi), Ordering::Less);
    assert_eq!(big7_hi.cmp_fast(&big7), Ordering::Greater);
    assert_eq!(big7.cmp_fast(&big7), Ordering::Equal);
    assert_eq!(big7_neg.cmp_fast(&big7), Ordering::Less);
    assert!(big7.eq_fast(&big7));
    assert!(!big7.eq_fast(&big7_hi));
    assert_eq!(big7.cmp_i32(i32::MAX), Ordering::Greater);
    assert_eq!(big7_neg.cmp_i32(i32::MIN), Ordering::Less);
}

#[test]
fn schoolbook_and_small_mul_sqr_match_u128_for_1_to_70_limbs() {
    fn next_xorshift(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    fn pattern(kind: usize, len: usize, state: &mut u64) -> Vec<u64> {
        match kind {
            0 => vec![0u64; len],
            1 => vec![u64::MAX; len],
            2 => (0..len)
                .map(|i| if i % 2 == 0 { 0 } else { u64::MAX })
                .collect(),
            _ => (0..len).map(|_| next_xorshift(state)).collect(),
        }
    }

    fn ref_mul(a: &[u64], b: &[u64]) -> Vec<u64> {
        let mut out = vec![0u64; a.len() + b.len()];
        for (i, &x) in a.iter().enumerate() {
            let mut carry = 0u128;
            for (j, &y) in b.iter().enumerate() {
                let sum = u128::from(out[i + j]) + u128::from(x) * u128::from(y) + carry;
                out[i + j] = sum as u64;
                carry = sum >> 64;
            }
            out[i + b.len()] = carry as u64;
        }
        out
    }

    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for len in 1usize..=70 {
        for kind in 0..4 {
            let a = pattern(kind, len, &mut state);
            let b = pattern(kind, len, &mut state);
            let other_len = (len * 37) % 70 + 1;
            let c = pattern(kind, other_len, &mut state);
            let mut sq = vec![0u64; 2 * len];
            let written = super::arith::sqr_schoolbook_into(&a, &mut sq);
            assert_eq!(
                sq[..written],
                ref_mul(&a, &a)[..],
                "sqr len={len} kind={kind}"
            );
            let mut same = vec![0u64; 2 * len];
            let written = super::arith::mul_schoolbook_into(&a, &b, &mut same);
            assert_eq!(
                same[..written],
                ref_mul(&a, &b)[..],
                "mul len={len} kind={kind}"
            );
            let mut rect = vec![0u64; len + other_len];
            let written = super::arith::mul_schoolbook_into(&a, &c, &mut rect);
            assert_eq!(
                rect[..written],
                ref_mul(&a, &c)[..],
                "mul rect len={len} kind={kind}"
            );
        }
    }
    for case in 0..35 {
        let kind = if case < 3 { case } else { 3 };
        let a4_vec = pattern(kind, 4, &mut state);
        let b4_vec = pattern(kind, 4, &mut state);
        let a6_vec = pattern(kind, 6, &mut state);
        let b6_vec = pattern(kind, 6, &mut state);
        let a4: [u64; 4] = a4_vec.try_into().unwrap();
        let b4: [u64; 4] = b4_vec.try_into().unwrap();
        let a6: [u64; 6] = a6_vec.try_into().unwrap();
        let b6: [u64; 6] = b6_vec.try_into().unwrap();
        assert_eq!(
            super::small::mul_4x4(a4, b4)[..],
            ref_mul(&a4, &b4)[..],
            "mul_4x4 case={case}"
        );
        assert_eq!(
            super::small::sqr_4(a4)[..],
            ref_mul(&a4, &a4)[..],
            "sqr_4 case={case}"
        );
        assert_eq!(
            super::small::mul_6x6(a6, b6)[..],
            ref_mul(&a6, &b6)[..],
            "mul_6x6 case={case}"
        );
    }
}
