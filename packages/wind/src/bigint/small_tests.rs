// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::cmp::Ordering;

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
fn five_limb_operands_fall_back_for_arith_and_compare_exact() {
    let big5 = from_limbs(Sign::Plus, &[1, 0, 0, 0, 1]);
    let big5_neg = from_limbs(Sign::Minus, &[1, 0, 0, 0, 1]);
    let big5_hi = from_limbs(Sign::Plus, &[1, 0, 0, 0, 2]);
    let one = BigInt::ONE;
    assert!(big5.try_add_small(&one).is_none());
    assert!(one.try_add_small(&big5).is_none());
    assert!(big5.try_sub_small(&one).is_none());
    assert!(big5.try_mul_small(&BigInt::from(2)).is_none());
    assert!(big5.try_mul_small(&big5).is_none());
    assert!(big5.try_sub_i32_small(1).is_none());
    assert_eq!(big5.try_sub_i32_small(0), Some(big5.clone()));
    assert_eq!(big5.cmp_fast(&big5_hi), Ordering::Less);
    assert_eq!(big5_hi.cmp_fast(&big5), Ordering::Greater);
    assert_eq!(big5.cmp_fast(&big5), Ordering::Equal);
    assert_eq!(big5_neg.cmp_fast(&big5), Ordering::Less);
    assert!(big5.eq_fast(&big5));
    assert!(!big5.eq_fast(&big5_hi));
    assert_eq!(big5.cmp_i32(i32::MAX), Ordering::Greater);
    assert_eq!(big5_neg.cmp_i32(i32::MIN), Ordering::Less);
}
