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
    let digits = v.magnitude().to_u64_digits();
    if v.is_zero() {
        assert_eq!(v.sign(), Sign::Zero);
        assert!(digits.is_empty());
        assert!(v.magnitude().heap_limbs().is_none());
    }
    if let Some(&top) = digits.last() {
        assert_ne!(top, 0);
    }
    if digits.len() > super::INLINE_LIMBS {
        assert_eq!(v.magnitude().heap_limbs(), Some(digits.as_slice()));
        assert_eq!(v.magnitude().limb_bytes(), digits.len() * 8);
    } else {
        assert!(v.magnitude().heap_limbs().is_none());
        assert_eq!(v.magnitude().limb_bytes(), 0);
    }
    if v.magnitude().to_u64().is_some() {
        assert!(digits.len() <= 1);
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

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_wide_mul_and_sqr_match_portable() {
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    fn pattern(kind: usize, len: usize, rng: &mut Rng) -> Vec<u64> {
        match kind {
            0 => vec![0u64; len],
            1 => vec![u64::MAX; len],
            2 => (0..len)
                .map(|i| if i % 2 == 0 { 0 } else { u64::MAX })
                .collect(),
            _ => (0..len).map(|_| rng.next()).collect(),
        }
    }

    let edges = [
        0u64,
        1,
        2,
        u64::from(u32::MAX),
        1u64 << 32,
        (1u64 << 63) - 1,
        1u64 << 63,
        u64::MAX - 1,
        u64::MAX,
    ];
    for &a in &edges {
        assert_eq!(
            super::arith::mul_wide(a, a),
            super::arith::mul_wide_portable(a, a)
        );
        assert_eq!(super::wide::sqr_wide(a), super::arith::sqr_wide(a));
        for &b in &edges {
            assert_eq!(
                super::arith::mul_wide(a, b),
                super::arith::mul_wide_portable(a, b),
                "mul_wide {a} {b}"
            );
            assert_eq!(
                super::wide::mul_wide(a, b),
                super::arith::mul_wide_portable(a, b),
                "wide mul_wide {a} {b}"
            );
        }
    }
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..500 {
        let a = rng.next();
        let b = rng.next();
        assert_eq!(
            super::arith::mul_wide(a, b),
            super::arith::mul_wide_portable(a, b)
        );
        assert_eq!(
            super::wide::mul_wide(a, b),
            super::arith::mul_wide_portable(a, b)
        );
        assert_eq!(super::wide::sqr_wide(a), super::arith::sqr_wide(a));
        assert_eq!(super::wide::sqr_wide(b), super::arith::sqr_wide(b));
    }

    let scalars = [
        0u64,
        1,
        u64::from(u32::MAX),
        1u64 << 32,
        u64::MAX - 1,
        u64::MAX,
        rng.next(),
    ];
    for len in 1usize..=16 {
        for kind in 0..4 {
            let limbs = pattern(kind, len, &mut rng);
            for &scalar in &scalars {
                assert_eq!(
                    super::arith::mul_by_u64(&limbs, scalar).unwrap(),
                    super::arith::mul_by_u64_portable(&limbs, scalar).unwrap(),
                    "mul_by_u64 len={len} kind={kind} scalar={scalar}"
                );
            }
        }
    }
    for len in 1usize..=6 {
        for kind in 0..4 {
            let limbs = pattern(kind, len, &mut rng);
            for &scalar in &scalars {
                for sign in [Sign::Plus, Sign::Minus] {
                    assert_eq!(
                        super::small::mul_small_by_u64(sign, &limbs, scalar),
                        super::small::mul_small_by_u64_portable(sign, &limbs, scalar),
                        "mul_small_by_u64 len={len} kind={kind} scalar={scalar} sign={sign:?}"
                    );
                }
            }
        }
    }

    for len in 0usize..=36 {
        for kind in 0..4 {
            let a = pattern(kind, len, &mut rng);
            let b = pattern(kind, len, &mut rng);
            let other_len = (len * 13) % 36 + 1;
            let c = pattern(kind, other_len, &mut rng);
            assert_eq!(
                super::arith::mul_schoolbook(&a, &b).unwrap(),
                super::arith::mul_schoolbook_portable(&a, &b).unwrap(),
                "mul_schoolbook len={len} kind={kind}"
            );
            assert_eq!(
                super::arith::sqr_schoolbook(&a).unwrap(),
                super::arith::sqr_schoolbook_portable(&a).unwrap(),
                "sqr_schoolbook len={len} kind={kind}"
            );
            for (x, y) in [(&a[..], &b[..]), (&a[..], &c[..]), (&c[..], &a[..])] {
                let mut got = vec![0xDEAD_BEEF_DEAD_BEEF_u64; x.len() + y.len()];
                let mut expected = got.clone();
                let got_len = super::arith::mul_schoolbook_into(x, y, &mut got);
                let expected_len = super::arith::mul_schoolbook_into_portable(x, y, &mut expected);
                assert_eq!(got_len, expected_len);
                assert_eq!(got, expected, "mul_schoolbook_into len={len} kind={kind}");
            }
            let mut got = vec![0xDEAD_BEEF_DEAD_BEEF_u64; 2 * len];
            let mut expected = got.clone();
            let got_len = super::arith::sqr_schoolbook_into(&a, &mut got);
            let expected_len = super::arith::sqr_schoolbook_into_portable(&a, &mut expected);
            assert_eq!(got_len, expected_len);
            assert_eq!(got, expected, "sqr_schoolbook_into len={len} kind={kind}");
        }
    }

    for len in 2usize..=6 {
        for case in 0..54usize {
            let kind = if case < 4 { case } else { 3 };
            let a_vec = pattern(kind, len, &mut rng);
            let b_vec = pattern(kind, len, &mut rng);
            assert_eq!(
                super::small::mul_small_slices(&a_vec, &b_vec),
                super::small::mul_small_slices_portable(&a_vec, &b_vec),
                "mul_small_slices len={len} case={case}"
            );
            assert_eq!(
                super::small::sqr_small_slices(&a_vec),
                super::small::sqr_small_slices_portable(&a_vec),
                "sqr_small_slices len={len} case={case}"
            );
            if len == 4 {
                let a: [u64; 4] = a_vec[..].try_into().unwrap();
                let b: [u64; 4] = b_vec[..].try_into().unwrap();
                assert_eq!(
                    super::small::mul_4x4(a, b),
                    super::small::mul_4x4_portable(a, b),
                    "mul_4x4 case={case}"
                );
                assert_eq!(
                    super::small::sqr_4(a),
                    super::small::sqr_4_portable(a),
                    "sqr_4 case={case}"
                );
            }
            if len == 6 {
                let a: [u64; 6] = a_vec[..].try_into().unwrap();
                let b: [u64; 6] = b_vec[..].try_into().unwrap();
                assert_eq!(
                    super::small::mul_6x6(a, b),
                    super::small::mul_6x6_portable(a, b),
                    "mul_6x6 case={case}"
                );
                let got = super::wide::sqr_6(a);
                let mut expected = [0u64; 12];
                let expected_len = super::arith::sqr_schoolbook_into_portable(&a, &mut expected);
                assert_eq!(expected_len, 12);
                assert_eq!(got, expected, "sqr_6 case={case}");
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_wide_mul_8x8_and_sqr_8_match_portable() {
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut cases: Vec<[u64; 8]> = Vec::new();
    cases.push([0u64; 8]);
    cases.push([u64::MAX; 8]);
    cases.push(core::array::from_fn(
        |i| {
            if i % 2 == 0 { 0 } else { u64::MAX }
        },
    ));
    for index in 0..8 {
        let mut a = [0u64; 8];
        a[index] = u64::MAX;
        cases.push(a);
    }
    let mut pairs = Vec::new();
    for _ in 0..60 {
        let a = core::array::from_fn(|_| rng.next());
        let b = core::array::from_fn(|_| rng.next());
        pairs.push((a, b));
    }
    for (i, &a) in cases.iter().enumerate() {
        let mut expected = [0u64; 16];
        let len = super::arith::sqr_schoolbook_into_portable(&a, &mut expected);
        assert_eq!(len, 16);
        assert_eq!(super::wide::sqr_8(a), expected, "sqr_8 case={i}");
        for (j, &b) in cases.iter().enumerate() {
            let mut expected = [0u64; 16];
            let len = super::arith::mul_schoolbook_into_portable(&a, &b, &mut expected);
            assert_eq!(len, 16);
            assert_eq!(super::wide::mul_8x8(a, b), expected, "mul_8x8 case={i},{j}");
        }
    }
    for (case, (a, b)) in pairs.into_iter().enumerate() {
        let mut expected = [0u64; 16];
        let len = super::arith::mul_schoolbook_into_portable(&a, &b, &mut expected);
        assert_eq!(len, 16);
        assert_eq!(
            super::wide::mul_8x8(a, b),
            expected,
            "mul_8x8 random={case}"
        );
        let mut expected_sq = [0u64; 16];
        let len = super::arith::sqr_schoolbook_into_portable(&a, &mut expected_sq);
        assert_eq!(len, 16);
        assert_eq!(super::wide::sqr_8(a), expected_sq, "sqr_8 random={case}");
    }
}

#[test]
fn inline_slice_construction_and_zero_combine_are_canonical() {
    let slices: &[&[u64]] = &[
        &[],
        &[0],
        &[0, 0, 0],
        &[7],
        &[7, 0, 0],
        &[1, 2],
        &[1, 2, 3],
        &[1, 2, 3, 4],
        &[1, 2, 3, 4, 5],
        &[1, 2, 3, 4, 5, 6],
        &[1, 2, 3, 4, 5, 6, 0],
        &[1, 2, 3, 4, 5, 6, 7],
        &[1, 2, 3, 4, 5, 6, 7, 8, 9],
    ];
    for &limbs in slices {
        for sign in [Sign::Zero, Sign::Plus, Sign::Minus] {
            let got = BigInt::try_from_u64_slice(sign, limbs).unwrap();
            let expected = BigInt::from_biguint(sign, BigUint::from_u64_vec(limbs.to_vec()));
            assert_eq!(got, expected, "slice {limbs:?} sign {sign:?}");
            check_canonical(&got);
        }
    }
    #[cfg(target_pointer_width = "64")]
    {
        let arrays = [
            [0u64; 6],
            [5, 0, 0, 0, 0, 0],
            [1, 2, 3, 4, 0, 0],
            [u64::MAX; 6],
        ];
        for arr in arrays {
            for sign in [Sign::Zero, Sign::Plus, Sign::Minus] {
                let got = BigInt::from_inline_limbs(sign, arr);
                let expected = from_limbs(sign, &arr);
                assert_eq!(got, expected, "array {arr:?} sign {sign:?}");
                check_canonical(&got);
            }
        }
        let big7 = from_limbs(Sign::Plus, &[1, 0, 0, 0, 0, 0, 1]);
        assert!(BigInt::ZERO.try_add_small(&big7).is_none());
        assert!(big7.try_add_small(&BigInt::ZERO).is_none());
        assert!(BigInt::ZERO.try_sub_small(&big7).is_none());
        let sum = from_limbs(Sign::Plus, &[u64::MAX; 6])
            .try_add_small(&BigInt::ONE)
            .expect("6-limb carry");
        assert_eq!(sum, from_limbs(Sign::Plus, &[0, 0, 0, 0, 0, 0, 1]));
        check_canonical(&sum);
    }
}

#[cfg(target_arch = "x86_64")]
fn check_wide_mul_sqr<const N: usize, const N2: usize>(
    mul_fn: fn(&[u64; N], &[u64; N], &mut [u64; N2]),
    sqr_fn: fn(&[u64; N], &mut [u64; N2]),
) {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }
    let half = N / 2;
    let mut cases: Vec<[u64; N]> = vec![
        [0u64; N],
        [u64::MAX; N],
        core::array::from_fn(|i| if i % 2 == 0 { 0 } else { u64::MAX }),
        core::array::from_fn(|i| if i < half { 0 } else { u64::MAX }),
        core::array::from_fn(|i| if i < half { u64::MAX } else { 0 }),
    ];
    let mut top_one = [0u64; N];
    top_one[N - 1] = 1;
    cases.push(top_one);
    let mut top_max = [0u64; N];
    top_max[N - 1] = u64::MAX;
    cases.push(top_max);
    for (i, a) in cases.iter().enumerate() {
        let mut got_sq = [0u64; N2];
        let mut exp_sq = [0u64; N2];
        sqr_fn(a, &mut got_sq);
        super::arith::sqr_schoolbook_into_portable(a, &mut exp_sq);
        assert_eq!(got_sq, exp_sq, "sqr_{N} edge={i}");
        for (j, b) in cases.iter().enumerate() {
            let mut got = [0u64; N2];
            let mut exp = [0u64; N2];
            mul_fn(a, b, &mut got);
            super::arith::mul_schoolbook_into_portable(a, b, &mut exp);
            assert_eq!(got, exp, "mul_{N} edge={i},{j}");
        }
    }
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ N as u64);
    for case in 0..30 {
        let a: [u64; N] = core::array::from_fn(|_| rng.next());
        let b: [u64; N] = core::array::from_fn(|_| rng.next());
        let mut got = [0u64; N2];
        let mut exp = [0u64; N2];
        mul_fn(&a, &b, &mut got);
        super::arith::mul_schoolbook_into_portable(&a, &b, &mut exp);
        assert_eq!(got, exp, "mul_{N} random={case}");
        let mut got_sq = [0u64; N2];
        let mut exp_sq = [0u64; N2];
        sqr_fn(&a, &mut got_sq);
        super::arith::sqr_schoolbook_into_portable(&a, &mut exp_sq);
        assert_eq!(got_sq, exp_sq, "sqr_{N} random={case}");
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_wide_mul_9_16_32_and_sqr_match_schoolbook() {
    check_wide_mul_sqr::<9, 18>(super::wide::mul_9x9_into, super::wide::sqr_9_into);
    check_wide_mul_sqr::<16, 32>(super::wide::mul_16x16_into, super::wide::sqr_16_into);
    check_wide_mul_sqr::<32, 64>(super::wide::mul_32x32_into, super::wide::sqr_32_into);
}
