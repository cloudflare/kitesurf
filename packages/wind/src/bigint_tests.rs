// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::hash::{Hash, Hasher};

use super::*;

fn u(text: &str) -> BigUint {
    BigUint::parse_bytes(text.as_bytes(), 10).expect("decimal uint")
}
fn i(text: &str) -> BigInt {
    BigInt::parse_bytes(text.as_bytes(), 10).expect("decimal int")
}
fn pow2(bits: u32) -> BigInt {
    BigInt::ONE << bits
}

#[test]
fn zero_and_sign_normalization() {
    assert_eq!(BigInt::ZERO.sign(), Sign::Zero);
    assert!(BigInt::ZERO.is_zero());
    assert_eq!(BigInt::new(Sign::Minus, vec![0, 0]), BigInt::ZERO);
    assert_eq!(BigInt::new(Sign::Plus, vec![5, 0]), BigInt::from(5));
    assert_eq!(
        BigInt::from_biguint(Sign::Minus, BigUint::ZERO),
        BigInt::ZERO
    );
    assert_eq!(BigUint::new(vec![0, 0, 0]), BigUint::ZERO);
    assert_eq!(BigInt::default(), BigInt::ZERO);
    assert_eq!(BigUint::default(), BigUint::ZERO);
    assert_eq!(-BigInt::ZERO, BigInt::ZERO);
    assert_eq!(BigInt::ONE.sign(), Sign::Plus);
    assert_eq!(BigInt::NEG_ONE.sign(), Sign::Minus);
    assert_eq!(BigInt::ZERO.to_string(), "0");
    assert_eq!(BigInt::NEG_ONE.to_string(), "-1");
}

#[test]
fn accessors_and_digit_iterators() {
    let small = BigUint::from(0u8);
    assert_eq!(small.bits(), 0);
    assert!(!small.bit(0));
    assert_eq!(small.iter_u32_digits().collect::<Vec<_>>(), Vec::new());
    assert_eq!(small.to_u64_digits(), Vec::new());
    assert_eq!(small.to_u64(), Some(0));
    let value = BigUint::from(255u32);
    assert_eq!(value.bits(), 8);
    assert!(value.bit(0) && value.bit(7) && !value.bit(8));
    assert_eq!(value.to_str_radix(16), "ff");
    let wide = BigUint::from(1u8) << 64u32;
    assert_eq!(wide.bits(), 65);
    assert!(wide.bit(64) && !wide.bit(63));
    assert_eq!(wide.iter_u32_digits().collect::<Vec<_>>(), vec![0, 0, 1]);
    let mut digits = wide.iter_u32_digits();
    assert_eq!(digits.len(), 3);
    assert_eq!(digits.next_back(), Some(1));
    assert_eq!(wide.to_u64_digits(), vec![0, 1]);
    assert_eq!(wide.to_u64(), None);
    assert_eq!(BigInt::from(wide).to_u64_digits(), (Sign::Plus, vec![0, 1]));
    let negative = BigInt::from(-5i32);
    assert_eq!(negative.sign(), Sign::Minus);
    assert_eq!(negative.magnitude(), &BigUint::from(5u8));
    assert_eq!(negative.bits(), 3);
    assert!(negative.bit(0) && negative.bit(1) && !negative.bit(2) && negative.bit(3));
    assert_eq!(negative.to_u64(), None);
    assert_eq!(negative.to_u64_digits(), (Sign::Minus, vec![5]));
    assert!(BigInt::from(-1i8).bit(100));
    assert_eq!(BigInt::from(i128::MIN).bits(), 128);
}

#[test]
fn addition_and_subtraction_carry_across_limbs() {
    let max1 = BigUint::from(u32::MAX);
    assert_eq!(&max1 + &BigUint::ONE, BigUint::from(1u8) << 32u32);
    let max2 = (BigUint::from(1u8) << 64u32) - BigUint::ONE;
    assert_eq!(&max2 + &BigUint::ONE, BigUint::from(1u8) << 64u32);
    let max3 = (BigUint::from(1u8) << 96u32) - BigUint::ONE;
    assert_eq!(&max3 + &BigUint::ONE, BigUint::from(1u8) << 96u32);
    let max8 = (BigUint::from(1u8) << 256u32) - BigUint::ONE;
    let power8 = BigUint::from(1u8) << 256u32;
    assert_eq!(&max8 + &BigUint::ONE, power8);
    assert_eq!(&power8 - &BigUint::ONE, max8);
    assert_eq!(
        &max3 - &max2,
        (BigUint::from(1u8) << 64u32) * BigUint::from(u32::MAX)
    );
    assert_eq!(i("-5") + i("3"), i("-2"));
    assert_eq!(i("5") - i("-3"), i("8"));
    assert_eq!(i("-5") - i("-3"), i("-2"));
    assert_eq!(i("-5") + i("5"), BigInt::ZERO);
    let mut total = i("-10");
    total += i("25");
    total -= i("3");
    assert_eq!(total, i("12"));
    let mut unsigned = BigUint::ONE;
    unsigned += 1u8;
    assert_eq!(unsigned, BigUint::from(2u8));
}

#[test]
fn multiplication_across_limbs() {
    let two32 = BigUint::from(1u8) << 32u32;
    assert_eq!(&two32 * &two32, BigUint::from(1u8) << 64u32);
    assert_eq!(u("1000000000") * u("1000000000"), u("1000000000000000000"));
    let max64 = BigUint::from(u64::MAX);
    assert_eq!(
        &max64 * &max64,
        u("340282366920938463426481119284349108225")
    );
    assert_eq!(i("-123456789") * i("987654321"), i("-121932631112635269"));
    let mut product = i("-7");
    product *= i("-6");
    assert_eq!(product, i("42"));
    let mut uproduct = BigUint::from(3u8);
    uproduct *= BigUint::from(5u8);
    assert_eq!(uproduct, BigUint::from(15u8));
}

#[test]
fn division_single_limb_and_knuth_d() {
    assert_eq!(
        u("1000").div_rem(&BigUint::from(7u8)),
        (BigUint::from(142u8), BigUint::from(6u8))
    );
    let base = BigUint::from(1u8) << 64u32;
    let dividend = BigUint::from(1u8) << 128u32;
    assert_eq!(
        dividend.div_rem(&base),
        (BigUint::from(1u8) << 64u32, BigUint::ZERO)
    );
    let v = BigUint::new(vec![0xFFFF_FFFF, 0xFFFF_FFFF, 0x8000_0000]);
    let n = BigUint::new(vec![0xFFFF_FFFD, 0xFFFF_FFFF, 1, 1]);
    let r = BigUint::new(vec![0xFFFF_FFFE, 0xFFFF_FFFF, 0x8000_0000]);
    assert_eq!(n.div_rem(&v), (BigUint::ONE, r));
    let shifted_v = (BigUint::from(1u8) << 70u32) + BigUint::from(12345u16);
    let shifted_q = (BigUint::from(1u8) << 100u32) + BigUint::from(7u8);
    let shifted_n = &shifted_v * &shifted_q;
    assert_eq!(shifted_n.div_rem(&shifted_v), (shifted_q, BigUint::ZERO));
    assert_eq!(i("-7") / i("2"), i("-3"));
    assert_eq!(i("-7") % i("2"), i("-1"));
    assert_eq!(i("7") / i("-2"), i("-3"));
    assert_eq!(i("7") % i("-2"), i("1"));
    assert_eq!(i("-7") / i("-2"), i("3"));
    assert_eq!(i("-7") % i("-2"), i("-1"));
    assert_eq!(i("-100") / i("10"), i("-10"));
    assert_eq!(i("-100") % i("10"), BigInt::ZERO);
    assert_eq!(
        i("123456789012345678901234567890") / i("1000000000000000000"),
        i("123456789012")
    );
}

#[test]
fn knuth_d_matches_identity_on_many_limbs() {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for case in 0..120 {
        let ulen = 3 + (next() as usize % 8);
        let vlen = 2 + (next() as usize % (ulen - 1));
        let mut u_limbs: Vec<u32> = (0..ulen).map(|_| next() as u32).collect();
        let mut v_limbs: Vec<u32> = (0..vlen).map(|_| next() as u32).collect();
        if u_limbs.iter().all(|&x| x == 0) {
            u_limbs[0] = 1;
        }
        if v_limbs.iter().all(|&x| x == 0) {
            v_limbs[0] = 1;
        }
        let dividend = BigUint::new(u_limbs);
        let divisor = BigUint::new(v_limbs);
        let (q, r) = dividend.div_rem(&divisor);
        assert!(r < divisor, "case {case}");
        assert_eq!(&q * &divisor + &r, dividend, "case {case}");
    }
}

#[test]
fn bitwise_uses_twos_complement() {
    assert_eq!(i("-5") & i("3"), i("3"));
    assert_eq!(i("-5") | i("2"), i("-5"));
    assert_eq!(i("-5") ^ i("3"), i("-8"));
    assert_eq!(i("-5") & i("-3"), i("-7"));
    assert_eq!(i("-5") | i("-3"), i("-1"));
    assert_eq!(i("-5") ^ i("-3"), i("6"));
    assert_eq!(!i("5"), i("-6"));
    assert_eq!(!i("-5"), i("4"));
    assert_eq!(!i("0"), i("-1"));
    assert_eq!(i("-1") & i("9007199254740991"), i("9007199254740991"));
    assert_eq!(i("-1") | i("9007199254740991"), i("-1"));
    assert_eq!(i("-1") ^ i("-1"), BigInt::ZERO);
    let big = pow2(100);
    assert_eq!((-big.clone()) & (big.clone() - BigInt::ONE), BigInt::ZERO);
    assert_eq!((-big.clone()) | (big.clone() - BigInt::ONE), i("-1"));
    assert_eq!((-big.clone()) ^ (big - BigInt::ONE), i("-1"));
}

#[test]
fn shifts_and_negative_arithmetic_right_shift() {
    assert_eq!(i("8") << 2u32, i("32"));
    assert_eq!(i("8") >> 2u32, i("2"));
    assert_eq!(i("-3") << 4u32, i("-48"));
    assert_eq!(i("-5") >> 1u32, i("-3"));
    assert_eq!(i("-9") >> 3u32, i("-2"));
    assert_eq!(i("-8") >> 3u32, i("-1"));
    assert_eq!(i("-1") >> 100u32, i("-1"));
    assert_eq!(i("1000") >> 1000u32, BigInt::ZERO);
    assert_eq!(i("0") << 100u32, BigInt::ZERO);
    assert_eq!(BigInt::ONE << 127u32, pow2(127));
    assert_eq!(pow2(127) >> 127u32, BigInt::ONE);
    let wide = BigUint::from(1u8) << 64u32;
    assert_eq!(wide.clone() >> 32u64, BigUint::from(1u8) << 32usize);
    assert_eq!(wide >> 64usize, BigUint::ONE);
}

#[test]
fn radix_parse_and_format_round_trips() {
    let values = [
        i("0"),
        i("1"),
        i("-1"),
        i("255"),
        i("123456789012345678901234567890"),
        i("-10000000000000000000000000000000000000000"),
        pow2(200) + i("12345"),
        i("-9876543210987654321098765432109876543210"),
    ];
    for radix in [2u32, 8, 10, 16, 36] {
        for value in &values {
            let text = value.to_str_radix(radix);
            assert_eq!(
                BigInt::parse_bytes(text.as_bytes(), radix).as_ref(),
                Some(value)
            );
        }
    }
    assert_eq!(i("255").to_str_radix(16), "ff");
    assert_eq!(i("-255").to_str_radix(36), "-73");
    assert_eq!(i("255").to_str_radix(2), "11111111");
    assert_eq!(i("255").to_str_radix(8), "377");
    assert_eq!(i("1000").to_str_radix(10), "1000");
    assert_eq!(BigUint::parse_bytes(b"+42", 10), Some(u("42")));
    assert_eq!(BigUint::parse_bytes(b"1_000", 10), Some(u("1000")));
    assert_eq!(BigInt::parse_bytes(b"+42", 10), Some(i("42")));
    assert_eq!(BigInt::parse_bytes(b"-+42", 10), None);
    assert_eq!(BigInt::parse_bytes(b"++42", 10), None);
    assert_eq!(BigInt::parse_bytes(b"--42", 10), None);
    assert_eq!(BigInt::parse_bytes(b"", 10), None);
    assert_eq!(BigInt::parse_bytes(b"-0x1", 16), None);
    assert_eq!(BigUint::parse_bytes(b"12", 2), None);
    assert_eq!(BigUint::parse_bytes(b"12", 1), None);
    assert_eq!(BigUint::parse_bytes(b"_1", 10), None);
    assert_eq!(BigUint::parse_bytes(b"", 10), None);
}

#[test]
fn powers_and_comparisons() {
    assert_eq!(BigUint::from(2u8).pow(0), BigUint::ONE);
    assert_eq!(BigUint::from(2u8).pow(10), BigUint::from(1024u32));
    assert_eq!(BigUint::from(2u8).pow(64), BigUint::from(1u8) << 64u32);
    assert_eq!(BigUint::from(10u8).pow(30).to_str_radix(10).len(), 31);
    assert_eq!(i("-2").pow(3), i("-8"));
    assert_eq!(i("-2").pow(4), i("16"));
    assert_eq!(i("0").pow(0), BigInt::ONE);
    assert_eq!(i("0").pow(5), BigInt::ZERO);
    assert_eq!(i("10").pow(20), i("100000000000000000000"));
    assert!(i("-2") < i("-1"));
    assert!(i("-1") < BigInt::ZERO);
    assert!(BigInt::ZERO < i("1"));
    assert!(i("-100") < i("-99"));
    assert!(pow2(100) > pow2(99));
    assert_eq!(i("5").cmp(&i("5")), Ordering::Equal);
    let mut left = std::collections::hash_map::DefaultHasher::new();
    let mut right = std::collections::hash_map::DefaultHasher::new();
    i("-12345678901234567890").hash(&mut left);
    BigInt::parse_bytes(b"-12345678901234567890", 10)
        .unwrap()
        .hash(&mut right);
    assert_eq!(left.finish(), right.finish());
}

#[test]
fn u64_fast_path_boundaries() {
    let max = BigUint::from(u64::MAX);
    assert_eq!(max.as_u64(), Some(u64::MAX));
    assert_eq!(&max + &BigUint::ONE, BigUint::from(1u8) << 64u32);
    assert_eq!(&max * &max, u("340282366920938463426481119284349108225"));
    assert_eq!(&max << 1u32, BigUint::from(u128::from(u64::MAX) << 1));
    assert_eq!(&max << 63u32, BigUint::from(u128::from(u64::MAX) << 63));
    let wide = BigUint::from(1u128 << 65);
    assert_eq!(wide.as_u64(), None);
    assert_eq!(&wide >> 1u32, BigUint::from(1u128 << 64));
    assert_eq!(
        &BigUint::from(1u128 << 64) >> 1u32,
        BigUint::from(1u64 << 63)
    );
    let a = i("12345678901234567");
    let b = i("98765432109876543");
    assert_eq!(
        &a & &b,
        BigInt::from(12345678901234567u64 & 98765432109876543u64)
    );
    assert_eq!(
        &a | &b,
        BigInt::from(12345678901234567u64 | 98765432109876543u64)
    );
    assert_eq!(
        &a ^ &b,
        BigInt::from(12345678901234567u64 ^ 98765432109876543u64)
    );
}

#[test]
fn karatsuba_matches_schoolbook() {
    let mut state = 0x1234_5678_9abc_def1u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for &(la, lb) in &[(32usize, 32usize), (48, 48), (64, 64), (35, 70)] {
        assert_eq!(fast, slow, "sizes {la}x{lb}");
    }
}

#[test]
fn division_u64_fast_path_and_large_divisor() {
    let max = BigUint::from(u64::MAX);
    let base = BigUint::from(1u64 << 32);
    assert_eq!(
        max.div_rem(&base),
        (BigUint::from(u32::MAX), BigUint::from(u32::MAX))
    );
    assert_eq!(
        BigUint::from(1_000_000u64).div_rem(&BigUint::from(7u64)),
        (BigUint::from(142_857u64), BigUint::from(1u64))
    );
    let big = (BigUint::from(1u8) << 128u32) - BigUint::ONE;
    let small = BigUint::from(u32::MAX);
    let (q, r) = big.div_rem(&small);
    assert!(r < small);
    assert_eq!(&q * &small + &r, big);
    let v = (BigUint::from(1u8) << 1024u32) + BigUint::from(12345u16);
    let q_expected = (BigUint::from(1u8) << 1024u32) + BigUint::from(7u8);
    let n = &v * &q_expected + BigUint::from(99u8);
    assert_eq!(n.div_rem(&v), (q_expected, BigUint::from(99u8)));
}

#[test]
fn limb_bytes_counts_only_heap_limbs() {
    assert_eq!(BigUint::ZERO.limb_bytes(), 0);
    assert_eq!(BigUint::new(vec![1, 2]).limb_bytes(), 0);
    let two_limbs = BigUint::from(1u8) << 32u32;
    assert_eq!(two_limbs.limb_bytes(), 0);
    let three_limbs = BigUint::from(1u8) << 64u32;
    let signed = BigInt::from(1u8) << 64u32;
}

#[test]
fn size_cap_limits() {
    assert_eq!(MAX_BIGINT_BITS, 1_073_741_760);
    assert!(check_bits(1_073_741_760).is_ok());
    assert_eq!(check_bits(1_073_741_761), Err(BigIntOverflow));
    assert_eq!(try_vec_zeroed(usize::MAX), Err(BigIntOverflow));
    assert_eq!(try_vec_with_capacity(usize::MAX), Err(BigIntOverflow));
    assert_eq!(BigInt::ONE.checked_shl(1_073_741_760), Err(BigIntOverflow));
    assert_eq!(
        BigInt::from(2u8).checked_pow(1_073_741_760),
        Err(BigIntOverflow)
    );
    assert_eq!(crate::eval_fresh("0n << (1n << 40n)").unwrap(), "0");
    assert_eq!(crate::eval_fresh("1n ** (1n << 40n)").unwrap(), "1");
    assert_eq!(crate::eval_fresh("0n ** (1n << 40n)").unwrap(), "0");
    assert_eq!(crate::eval_fresh("(-1n) ** (1n << 40n)").unwrap(), "1");
    assert_eq!(
        crate::eval_fresh("BigInt.asUintN(2147483648, 5n)").unwrap(),
        "5"
    );
    assert_eq!(
        crate::eval_fresh("BigInt.asIntN(2147483648, -1n)").unwrap(),
        "-1"
    );
    for source in [
        "1n << 1073741760n",
        "1n << (1n << 40n)",
        "2n ** 1073741760n",
        "BigInt.asUintN(1073741761, -1n)",
    ] {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, crate::error::ErrorKind::RangeError, "{source}");
        assert_eq!(error.message, "Maximum BigInt size exceeded", "{source}");
    }
}

#[test]
fn checked_operations_and_parsing_cover_small_values() {
    let two = BigInt::from(2u8);
    assert_eq!(two.checked_add(&BigInt::from(3u8)), Ok(BigInt::from(5u8)));
    assert_eq!(two.checked_sub(&BigInt::from(5u8)), Ok(BigInt::from(-3i8)));
    assert_eq!(two.checked_mul(&BigInt::from(3u8)), Ok(BigInt::from(6u8)));
    assert_eq!(two.checked_shl(4), Ok(BigInt::from(32u8)));
    assert_eq!(two.checked_pow(5), Ok(BigInt::from(32u8)));
    assert_eq!(BigInt::from(-2i8).checked_pow(3), Ok(BigInt::from(-8i8)));
    assert_eq!(BigInt::try_parse_bytes(b"42", 10), Ok(Some(i("42"))));
    assert_eq!(BigInt::try_parse_bytes(b"nope", 10), Ok(None));
    assert_eq!(
        BigUint::try_parse_bytes(b"1010", 2),
        Ok(Some(BigUint::from(10u8)))
    );
    assert_eq!(BigUint::try_parse_bytes(b"2", 2), Ok(None));
}
    let fast_q = bigint_div::try_div(scratch, &x, &y).unwrap();
    let fast_r = bigint_div::try_rem(scratch, &x, &y).unwrap();
        let fast_q = bigint_div::try_div(&mut scratch, &x, &y).unwrap();
        let fast_r = bigint_div::try_rem(&mut scratch, &x, &y).unwrap();
        let fast_q = bigint_div::try_div(&mut scratch, &x, &y).unwrap();
        let fast_r = bigint_div::try_rem(&mut scratch, &x, &y).unwrap();
            let fast_q = bigint_div::try_div(&mut scratch, &big_x, &big_y).unwrap();
            let fast_r = bigint_div::try_rem(&mut scratch, &big_x, &big_y).unwrap();
            bigint_div::try_div(&mut scratch, &big_x, &big_y)
                .unwrap()
                .magnitude(),
            bigint_div::try_rem(&mut scratch, &big_x, &big_y)
                .unwrap()
                .magnitude(),
        assert_eq!(bigint_div::try_rem(&mut scratch, &x, &p).unwrap(), expected);
        assert_eq!(
            bigint_div::try_rem(&mut scratch, &neg_x, &p).unwrap(),
            -&expected
        );
