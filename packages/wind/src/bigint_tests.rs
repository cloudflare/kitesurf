// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::hash::{Hash, Hasher};
use alloc::vec;
use alloc::string::ToString;
use alloc::vec::Vec;

use super::*;
use crate::builtins::bigint_div::{self, DivisionScratch};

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
        let mut a: Vec<u64> = (0..la).map(|_| next()).collect();
        let mut b: Vec<u64> = (0..lb).map(|_| next()).collect();
        a[la - 1] |= 1 << 63;
        b[lb - 1] |= 1 << 63;
        let fast = BigUint::from_u64_vec(mul_limbs(&a, &b).unwrap());
        let slow = BigUint::from_u64_vec(mul_schoolbook(&a, &b).unwrap());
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
    let expected_bytes = |n: usize| if n <= INLINE_LIMBS { 0 } else { n * 8 };
    assert_eq!(BigUint::ZERO.limb_bytes(), 0);
    assert_eq!(BigUint::new(vec![1, 2]).limb_bytes(), 0);
    let two_limbs = BigUint::from(1u8) << 32u32;
    assert_eq!(two_limbs.limb_bytes(), expected_bytes(1));
    let three_limbs = BigUint::from(1u8) << 64u32;
    assert_eq!(three_limbs.limb_bytes(), expected_bytes(2));
    let max_inline = BigUint::from(1u8) << (64 * (INLINE_LIMBS - 1)) as u32;
    assert_eq!(max_inline.limb_bytes(), 0);
    let heap = BigUint::from(1u8) << (64 * INLINE_LIMBS) as u32;
    assert_eq!(heap.limb_bytes(), (INLINE_LIMBS + 1) * 8);
    let signed = BigInt::from(1u8) << (64 * INLINE_LIMBS) as u32;
    assert_eq!(signed.magnitude().limb_bytes(), (INLINE_LIMBS + 1) * 8);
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

struct TestRng(u64);

impl TestRng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn limbs(&mut self, len: usize) -> Vec<u64> {
        let mut limbs: Vec<u64> = (0..len).map(|_| self.next()).collect();
        if limbs.last() == Some(&0) {
            *limbs.last_mut().expect("nonempty") = 1;
        }
        limbs
    }
}

fn biguint_from_limbs(limbs: &[u64]) -> BigUint {
    BigUint::from_u64_vec(limbs.to_vec())
}

fn reference_mul(a: &[u64], b: &[u64]) -> Vec<u64> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut a32 = Vec::with_capacity(a.len() * 2);
    for &limb in a {
        a32.push(limb as u32);
        a32.push((limb >> 32) as u32);
    }
    let mut b32 = Vec::with_capacity(b.len() * 2);
    for &limb in b {
        b32.push(limb as u32);
        b32.push((limb >> 32) as u32);
    }
    let mut out = vec![0u32; a32.len() + b32.len()];
    for (i, &x) in a32.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b32.iter().enumerate() {
            let product = u64::from(x) * u64::from(y) + u64::from(out[i + j]) + carry;
            out[i + j] = product as u32;
            carry = product >> 32;
        }
        out[i + b32.len()] = carry as u32;
    }
    let mut limbs = Vec::with_capacity(out.len().div_ceil(2));
    for pair in out.chunks(2) {
        let hi = u64::from(pair.get(1).copied().unwrap_or(0));
        limbs.push(u64::from(pair[0]) | (hi << 32));
    }
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
    limbs
}

fn check_div_case(
    scratch: &mut DivisionScratch,
    a_limbs: &[u64],
    b_limbs: &[u64],
    q_limbs: &[u64],
    r_limbs: &[u64],
) {
    let a = biguint_from_limbs(a_limbs);
    let b = biguint_from_limbs(b_limbs);
    let expected_q = biguint_from_limbs(q_limbs);
    let expected_r = biguint_from_limbs(r_limbs);
    let (cold_q, cold_r) = a.div_rem(&b);
    assert_eq!(cold_q, expected_q);
    assert_eq!(cold_r, expected_r);
    assert_eq!(&cold_q * &b + &cold_r, a);
    assert!(cold_r < b);
    let x = BigInt::from_biguint(Sign::Plus, a.clone());
    let y = BigInt::from_biguint(Sign::Plus, b.clone());
    let fast_q = bigint_div::try_div(scratch, &x, &y).unwrap();
    let fast_r = bigint_div::try_rem(scratch, &x, &y).unwrap();
    assert_eq!(fast_q.magnitude(), &expected_q);
    assert_eq!(fast_r.magnitude(), &expected_r);
    assert!(fast_r.magnitude() < &b);
    assert_eq!(fast_q.magnitude() * &b + fast_r.magnitude(), a);
}

#[test]
fn bigint_u64_mul_and_sqr_match_reference() {
    let mut rng = TestRng(0x1234_5678_9abc_def1);
    let edges = [
        vec![u64::MAX],
        vec![u64::MAX; 2],
        vec![u64::MAX; 3],
        vec![u64::MAX; 5],
        vec![u64::MAX; 24],
        vec![u64::MAX; 40],
        vec![0, 1],
        vec![u64::MAX, 1],
        vec![0, 0, 1],
        vec![0x0123_4567_89ab_cdef, 0, 1],
        vec![1, 0, 0, 1],
    ];
    for a_limbs in &edges {
        for b_limbs in &edges {
            let a = biguint_from_limbs(a_limbs);
            let b = biguint_from_limbs(b_limbs);
            let expected = BigUint::from_u64_vec(reference_mul(a_limbs, b_limbs));
            assert_eq!(&a * &b, expected, "edges {a_limbs:?} x {b_limbs:?}");
        }
        let a = biguint_from_limbs(a_limbs);
        let expected = BigUint::from_u64_vec(reference_mul(a_limbs, a_limbs));
        assert_eq!(a.checked_sqr().unwrap(), expected);
        assert_eq!(&a * &a, expected);
    }
    for case in 0..80usize {
        let la = case % 40 + 1;
        let lb = (case * 17 + 9) % 40 + 1;
        let a_limbs = rng.limbs(la);
        let b_limbs = rng.limbs(lb);
        let a = biguint_from_limbs(&a_limbs);
        let b = biguint_from_limbs(&b_limbs);
        let expected = BigUint::from_u64_vec(reference_mul(&a_limbs, &b_limbs));
        assert_eq!(&a * &b, expected, "random {la}x{lb}");
        let expected_sqr = BigUint::from_u64_vec(reference_mul(&a_limbs, &a_limbs));
        assert_eq!(a.checked_sqr().unwrap(), expected_sqr, "random sqr {la}");
        assert_eq!(&a * &a, expected_sqr, "random ptr sqr {la}");
    }
}

#[test]
fn bigint_u64_division_identity_and_cached_reciprocal() {
    let mut rng = TestRng(0x9e37_79b9_7f4a_7c15);
    let mut scratch = DivisionScratch::default();
    for case in 0..120usize {
        let la = case % 40 + 1;
        let lb = (case * 13 + 5) % 40 + 1;
        let a_limbs = rng.limbs(la);
        let b_limbs = rng.limbs(lb);
        let a = biguint_from_limbs(&a_limbs);
        let b = biguint_from_limbs(&b_limbs);
        let (cold_q, cold_r) = a.div_rem(&b);
        assert!(cold_r < b);
        assert_eq!(&cold_q * &b + &cold_r, a, "cold div {la}/{lb}");
        let x = BigInt::from_biguint(Sign::Plus, a.clone());
        let y = BigInt::from_biguint(Sign::Plus, b.clone());
        let fast_q = bigint_div::try_div(&mut scratch, &x, &y).unwrap();
        let fast_r = bigint_div::try_rem(&mut scratch, &x, &y).unwrap();
        assert_eq!(fast_q.magnitude(), &cold_q, "fast q {la}/{lb}");
        assert_eq!(fast_r.magnitude(), &cold_r, "fast r {la}/{lb}");
        assert!(fast_r.magnitude() < &b);
        assert_eq!(fast_q.magnitude() * &b + fast_r.magnitude(), a);
    }
}

#[test]
fn bigint_u64_division_edges_match_python() {
    let mut scratch = DivisionScratch::default();
    let top_zero_x = [0, 0, 0, 0, 1];
    let top_zero_y = [u64::MAX; 4];
    check_div_case(&mut scratch, &top_zero_x, &top_zero_y, &[1], &[1]);
    let correction_x = [
        0x0580_5975_ed2f_89d9,
        0xffff_ffff_ffff_fffe,
        0x876f_3787_b9d1_79de,
    ];
    let correction_y = [0xf06d_3fef_7019_66a0, 0x876f_3787_b9d1_79e0];
    let correction_q = [0xffff_ffff_ffff_fffc];
    let correction_r = [0xc735_5933_ad95_2459, 0x2d4f_9e2f_772c_80e1];
    check_div_case(
        &mut scratch,
        &correction_x,
        &correction_y,
        &correction_q,
        &correction_r,
    );
    let equal = [0x0123_4567_89ab_cdef, 0x8000_0000_0000_0001];
    check_div_case(&mut scratch, &equal, &equal, &[1], &[]);
    let a_limbs = [
        0x1234_5678_9abc_def0,
        0xfedc_ba98_7654_3210,
        0x1111_2222_3333_4444,
    ];
    for d in [1u64, u64::MAX, 1u64 << 63, 0x8000_0000_0000_0001] {
        let a = biguint_from_limbs(&a_limbs);
        let b = BigUint::from(d);
        let (q, r) = a.div_rem(&b);
        let x = BigInt::from_biguint(Sign::Plus, a.clone());
        let y = BigInt::from_biguint(Sign::Plus, b.clone());
        let fast_q = bigint_div::try_div(&mut scratch, &x, &y).unwrap();
        let fast_r = bigint_div::try_rem(&mut scratch, &x, &y).unwrap();
        assert_eq!(fast_q.magnitude(), &q);
        assert_eq!(fast_r.magnitude(), &r);
        assert_eq!(&q * &b + &r, a);
        assert!(r < b);
    }
    for len in [1usize, 2, 3, 4] {
        let ones = vec![u64::MAX; len];
        check_div_case(&mut scratch, &ones, &ones, &[1], &[]);
        let mut sum_limbs = vec![0u64; len + 1];
        sum_limbs[len] = 1;
        check_div_case(&mut scratch, &sum_limbs, &ones, &[1], &[1]);
    }
}

#[test]
fn bigint_u64_shifts_and_u32_conversion_match_python() {
    let v_limbs = vec![
        0x0123_4567_89ab_cdef,
        0xfedc_ba98_7654_3210,
        0x8000_0000_0000_0001,
        0x0000_0000_0000_0001,
    ];
    let v = biguint_from_limbs(&v_limbs);
    let u32_digits = vec![
        0x89ab_cdef,
        0x0123_4567,
        0x7654_3210,
        0xfedc_ba98,
        0x0000_0001,
        0x8000_0000,
        0x0000_0001,
    ];
    assert_eq!(v.iter_u32_digits().collect::<Vec<_>>(), u32_digits);
    assert_eq!(v.iter_u32_digits().len(), u32_digits.len());
    let reversed: Vec<u32> = u32_digits.iter().rev().copied().collect();
    assert_eq!(v.iter_u32_digits().rev().collect::<Vec<_>>(), reversed);
    assert_eq!(BigUint::new(u32_digits.clone()), v);
    let signed = BigInt::new(Sign::Plus, u32_digits.clone());
    assert_eq!(signed.iter_u32_digits().collect::<Vec<_>>(), u32_digits);
    assert_eq!(v.to_u64_digits(), v_limbs);
    assert_eq!(
        BigUint::ZERO.iter_u32_digits().collect::<Vec<_>>(),
        Vec::new()
    );
    assert_eq!(BigUint::new(vec![1, 0, 0]), BigUint::ONE);
    let high = biguint_from_limbs(&[5, 0, 0, 1]);
    let low = biguint_from_limbs(&[1, 0, 0, 1]);
    assert_eq!(&high - &low, BigUint::from(4u8));
    let left_63 = [
        0x8000_0000_0000_0000,
        0x0091_a2b3_c4d5_e6f7,
        0xff6e_5d4c_3b2a_1908,
        0xc000_0000_0000_0000,
    ];
    let right_63 = [0xfdb9_7530_eca8_6420, 3, 3];
    let left_64 = [
        0,
        0x0123_4567_89ab_cdef,
        0xfedc_ba98_7654_3210,
        0x8000_0000_0000_0001,
        1,
    ];
    let right_64 = [0xfedc_ba98_7654_3210, 0x8000_0000_0000_0001, 1];
    let left_65 = [0, 0x0246_8acf_1357_9bde, 0xfdb9_7530_eca8_6420, 3, 3];
    let right_65 = [0xff6e_5d4c_3b2a_1908, 0xc000_0000_0000_0000];
    let cases: [(u32, &[u64], &[u64]); 4] = [
        (0, &v_limbs, &v_limbs),
        (63, &left_63, &right_63),
        (64, &left_64, &right_64),
        (65, &left_65, &right_65),
    ];
    for (shift, left, right) in cases {
        let expected_left = biguint_from_limbs(left);
        let expected_right = biguint_from_limbs(right);
        assert_eq!(&v << shift, expected_left, "left {shift}");
        assert_eq!(&v >> shift, expected_right, "right {shift}");
        let signed = BigInt::from_biguint(Sign::Plus, v.clone());
        assert_eq!(
            &signed << shift,
            BigInt::from_biguint(Sign::Plus, expected_left)
        );
        assert_eq!(
            &signed >> shift,
            BigInt::from_biguint(Sign::Plus, expected_right)
        );
    }
}

#[test]
fn bigint_kept_reciprocal_matches_plain_division() {
    let y1 = [0xf06d_3fef_7019_66a0, 0x876f_3787_b9d1_79e0];
    let y2 = [0x9e37_79b9_7f4a_7c15, 0xa5a5_a5a5_a5a5_a5a5];
    let x_limbs = [
        0x0123_4567_89ab_cdef,
        0xfedc_ba98_7654_3210,
        0xdead_beef_cafe_babe,
        0x1122_3344_5566_7788,
        0x99aa_bbcc_ddee_ff01,
    ];
    let expected: [(&[u64], &[u64], &[u64]); 2] = [
        (
            &y1,
            &[
                0x79a4_0235_ec04_a0fb,
                0x7ec6_f869_907a_0a72,
                0x2276_9a4c_c570_25a6,
                1,
            ],
            &[0x7c6b_4573_a620_2f0f, 0x01bb_29a3_808c_c320],
        ),
        (
            &y2,
            &[
                0xc1df_a7c7_23e2_9479,
                0x6af3_3cc2_d8b4_925d,
                0xed7c_3982_6e42_cfea,
            ],
            &[0xdf3e_c917_e631_0402, 0x76af_06a4_c7c2_2c67],
        ),
    ];
    let x = biguint_from_limbs(&x_limbs);
    let mut scratch = DivisionScratch::default();
    for _ in 0..3 {
        for (y_limbs, q_limbs, r_limbs) in expected {
            let y = biguint_from_limbs(y_limbs);
            let (cold_q, cold_r) = x.div_rem(&y);
            assert_eq!(cold_q, biguint_from_limbs(q_limbs));
            assert_eq!(cold_r, biguint_from_limbs(r_limbs));
            let big_x = BigInt::from_biguint(Sign::Plus, x.clone());
            let big_y = BigInt::from_biguint(Sign::Plus, y);
            let fast_q = bigint_div::try_div(&mut scratch, &big_x, &big_y).unwrap();
            let fast_r = bigint_div::try_rem(&mut scratch, &big_x, &big_y).unwrap();
            assert_eq!(fast_q.magnitude(), &cold_q);
            assert_eq!(fast_r.magnitude(), &cold_r);
        }
    }
    for d in [1u64, u64::MAX, 1u64 << 63, 3, 10] {
        let divisor = BigUint::from(d);
        let (cold_q, cold_r) = x.div_rem(&divisor);
        let big_x = BigInt::from_biguint(Sign::Plus, x.clone());
        let big_y = BigInt::from_biguint(Sign::Plus, divisor);
        assert_eq!(
            bigint_div::try_div(&mut scratch, &big_x, &big_y)
                .unwrap()
                .magnitude(),
            &cold_q
        );
        assert_eq!(
            bigint_div::try_rem(&mut scratch, &big_x, &big_y)
                .unwrap()
                .magnitude(),
            &cold_r
        );
    }
}

#[test]
fn bigint_pseudo_mersenne_rem_matches_python() {
    let cases = [
        (
            &[0xffff_fffe_ffff_fc2f, u64::MAX, u64::MAX, u64::MAX][..],
            &[
                0xfeef_98c1_be47_7be9,
                0,
                0,
                0,
                0xffff_fffd_ffed_21d7,
                u64::MAX,
                u64::MAX,
                u64::MAX,
            ][..],
            &[0xfedc_ba97_7654_2e40, u64::MAX, u64::MAX, u64::MAX][..],
        ),
        (
            &[
                0xffff_ffff_ffff_ffed,
                u64::MAX,
                u64::MAX,
                0x7fff_ffff_ffff_ffff,
            ][..],
            &[
                0xf012_3456_8145_dc6b,
                u64::MAX,
                u64::MAX,
                0x7fff_ffff_ffff_ffff,
                0xffff_ffff_ffc5_9a14,
                u64::MAX,
                u64::MAX,
                0x3fff_ffff_ffff_ffff,
            ][..],
            &[
                0xf012_3456_789a_bccc,
                u64::MAX,
                u64::MAX,
                0x7fff_ffff_ffff_ffff,
            ][..],
        ),
    ];
    let mut scratch = DivisionScratch::default();
    for (p_limbs, x_limbs, r_limbs) in cases {
        let p = BigInt::from_u64_slice(Sign::Plus, p_limbs);
        let x = BigInt::from_u64_slice(Sign::Plus, x_limbs);
        let expected = BigInt::from_u64_slice(Sign::Plus, r_limbs);
        assert_eq!(
            crate::builtins::bigint_mod::rem(&x, &p),
            Some(expected.clone())
        );
        assert_eq!(bigint_div::try_rem(&mut scratch, &x, &p).unwrap(), expected);
        let neg_x = -&x;
        assert_eq!(
            crate::builtins::bigint_mod::rem(&neg_x, &p),
            Some(-&expected)
        );
        assert_eq!(
            bigint_div::try_rem(&mut scratch, &neg_x, &p).unwrap(),
            -&expected
        );
    }
}

#[test]
fn bigint_exact_sizing_boundaries() {
    let expected_bytes = |n: usize| if n <= INLINE_LIMBS { 0 } else { n * 8 };
    let sum = biguint_from_limbs(&[u64::MAX, u64::MAX - 1]) + biguint_from_limbs(&[1, 0]);
    assert_eq!(sum.to_u64_digits(), vec![0, u64::MAX]);
    assert_eq!(sum.limb_bytes(), expected_bytes(2));
    let sum = biguint_from_limbs(&[u64::MAX, u64::MAX]) + biguint_from_limbs(&[1, 0]);
    assert_eq!(sum.to_u64_digits(), vec![0, 0, 1]);
    assert_eq!(sum.limb_bytes(), expected_bytes(3));
    let sum = biguint_from_limbs(&[u64::MAX, u64::MAX, u64::MAX]) + BigUint::from(1u8);
    assert_eq!(sum.to_u64_digits(), vec![0, 0, 0, 1]);
    assert_eq!(sum.limb_bytes(), expected_bytes(4));
    let zero = biguint_from_limbs(&[5, 0, 9]) - biguint_from_limbs(&[5, 0, 9]);
    assert_eq!(zero, BigUint::ZERO);
    assert_eq!(zero.limb_bytes(), 0);
    let small = biguint_from_limbs(&[0, 1, 9]) - biguint_from_limbs(&[1, 0, 9]);
    assert_eq!(small, BigUint::from(u64::MAX));
    assert_eq!(small.limb_bytes(), expected_bytes(1));
    let two = biguint_from_limbs(&[0, 2, 9]) - biguint_from_limbs(&[1, 0, 9]);
    assert_eq!(two.to_u64_digits(), vec![u64::MAX, 1]);
    assert_eq!(two.limb_bytes(), expected_bytes(2));
    let no_carry_limbs = [u64::MAX, u32::MAX as u64];
    let no_carry = biguint_from_limbs(&no_carry_limbs) * BigUint::from(u32::MAX);
    assert_eq!(
        no_carry.to_u64_digits(),
        reference_mul(&no_carry_limbs, &[u32::MAX as u64])
    );
    assert_eq!(no_carry.limb_bytes(), expected_bytes(2));
    let carry_limbs = [u64::MAX, 1u64 << 32];
    let carry = biguint_from_limbs(&carry_limbs) * BigUint::from(u32::MAX);
    assert_eq!(
        carry.to_u64_digits(),
        reference_mul(&carry_limbs, &[u32::MAX as u64])
    );
    assert_eq!(carry.limb_bytes(), expected_bytes(2));
    let square_limbs = [u64::MAX, u32::MAX as u64];
    let square = biguint_from_limbs(&square_limbs) * biguint_from_limbs(&square_limbs);
    assert_eq!(
        square.to_u64_digits(),
        reference_mul(&square_limbs, &square_limbs)
    );
    assert_eq!(square.limb_bytes(), expected_bytes(3));
    assert_eq!(square.to_u64_digits().len(), 3);
    let wider_a = [u64::MAX, 1u64 << 32];
    let wider = biguint_from_limbs(&wider_a) * biguint_from_limbs(&square_limbs);
    assert_eq!(
        wider.to_u64_digits(),
        reference_mul(&wider_a, &square_limbs)
    );
    assert_eq!(wider.limb_bytes(), expected_bytes(4));
    assert_eq!(wider.to_u64_digits().len(), 4);
    assert_eq!(mul_schoolbook(&[1], &[1]).unwrap(), vec![1]);
    let shift_62 = biguint_from_limbs(&[0, 1]) << 62u32;
    assert_eq!(shift_62.limb_bytes(), expected_bytes(2));
    let shift_63 = biguint_from_limbs(&[0, 1]) << 63u32;
    assert_eq!(shift_63.limb_bytes(), expected_bytes(2));
    let shift_63_carry = biguint_from_limbs(&[0, 2]) << 63u32;
    assert_eq!(shift_63_carry.limb_bytes(), expected_bytes(3));
    let right_1 = biguint_from_limbs(&[u64::MAX, 1]) >> 1u32;
    assert_eq!(right_1, BigUint::from(u64::MAX));
    assert_eq!(right_1.limb_bytes(), expected_bytes(1));
    let right_2 = biguint_from_limbs(&[u64::MAX, 2]) >> 1u32;
    assert_eq!(right_2.limb_bytes(), expected_bytes(2));
}

#[test]
fn schoolbook_stack_mul_and_sqr_match_reference_up_to_10_limbs() {
    let mut cases: Vec<Vec<u64>> = Vec::new();
    for len in 7..=10 {
        cases.push(vec![u64::MAX; len]);
        let mut sparse = vec![0u64; len];
        sparse[0] = 1;
        sparse[len / 2] = u64::MAX;
        sparse[len - 1] = 1;
        cases.push(sparse);
        let mut high_zero = vec![0x1234_5678_9abc_def0u64; len];
        high_zero[0] = u64::MAX;
        high_zero[len - 1] = (1u64 << 31) + 1;
        cases.push(high_zero);
    }
    for a_limbs in &cases {
        let a = biguint_from_limbs(a_limbs);
        let expected_sqr = reference_mul(a_limbs, a_limbs);
        if a_limbs.last().unwrap().leading_zeros() >= 32 {
            assert_eq!(expected_sqr.len(), 2 * a_limbs.len() - 1);
        }
        let sqr = a.checked_sqr().unwrap();
        let sqr_digits = sqr.to_u64_digits();
        assert_eq!(sqr_digits, expected_sqr, "checked_sqr {a_limbs:?}");
        assert_eq!(sqr.limb_bytes(), sqr_digits.len() * 8);
        let mul_self = &a * &a;
        assert_eq!(mul_self.to_u64_digits(), expected_sqr);
        assert_eq!(mul_self.limb_bytes(), expected_sqr.len() * 8);
        for b_limbs in &cases {
            let b = biguint_from_limbs(b_limbs);
            let expected = reference_mul(a_limbs, b_limbs);
            let checked = a.checked_mul(&b).unwrap();
            assert_eq!(checked.to_u64_digits(), expected);
            assert_eq!(checked.limb_bytes(), expected.len() * 8);
            let product = &a * &b;
            assert_eq!(product.to_u64_digits(), expected);
            assert_eq!(product.limb_bytes(), expected.len() * 8);
        }
    }
}

#[test]
fn inline_heap_boundary_transitions_and_canonical_ops() {
    let expected_bytes = |n: usize| if n <= INLINE_LIMBS { 0 } else { n * 8 };

    struct Fnv(u64);
    impl Hasher for Fnv {
        fn finish(&self) -> u64 {
            self.0
        }
        fn write(&mut self, bytes: &[u8]) {
            for &byte in bytes {
                self.0 ^= u64::from(byte);
                self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
    }
    let hash_of = |value: &BigUint| {
        let mut hasher = Fnv(0xcbf2_9ce4_8422_2325);
        value.hash(&mut hasher);
        hasher.finish()
    };

    let canonical_cases: &[&[u64]] = &[
        &[],
        &[7],
        &[1, 2],
        &[1, 0, 0, 4],
        &[1, 2, 3, 4, 5, 6],
        &[1, 2, 3, 4, 5, 6, 7],
    ];
    for limbs in canonical_cases {
        let mut padded = limbs.to_vec();
        padded.extend_from_slice(&[0, 0]);
        let from_slice = BigUint::from_u64_slice(&padded);
        let from_vec = BigUint::from_u64_vec(padded);
        let mut u32_digits = Vec::with_capacity(limbs.len() * 2 + 2);
        for &limb in *limbs {
            u32_digits.push(limb as u32);
            u32_digits.push((limb >> 32) as u32);
        }
        u32_digits.extend_from_slice(&[0, 0]);
        let from_new = BigUint::new(u32_digits);
        assert_eq!(from_slice.limb_bytes(), expected_bytes(limbs.len()));
        assert_eq!(from_slice.to_u64_digits(), limbs.to_vec());
        for other in [&from_vec, &from_new] {
            assert_eq!(&from_slice, other);
            assert_eq!(from_slice.cmp(other), Ordering::Equal);
            assert_eq!(other.cmp(&from_slice), Ordering::Equal);
            assert_eq!(other.limb_bytes(), expected_bytes(limbs.len()));
            assert_eq!(
                other.iter_u32_digits().collect::<Vec<_>>(),
                from_slice.iter_u32_digits().collect::<Vec<_>>()
            );
            assert_eq!(hash_of(other), hash_of(&from_slice));
        }
    }

    let max_inline_limbs = [u64::MAX; INLINE_LIMBS];
    let max_inline = biguint_from_limbs(&max_inline_limbs);
    assert_eq!(max_inline.limb_bytes(), 0);
    let promoted_sum = max_inline.checked_add(&BigUint::ONE).unwrap();
    let mut sum_digits = vec![0u64; INLINE_LIMBS];
    sum_digits.push(1);
    assert_eq!(promoted_sum.to_u64_digits(), sum_digits);
    assert_eq!(promoted_sum.limb_bytes(), (INLINE_LIMBS + 1) * 8);

    let doubled = max_inline.checked_mul(&BigUint::from(2u64)).unwrap();
    assert_eq!(
        doubled.to_u64_digits(),
        reference_mul(&max_inline_limbs, &[2])
    );
    assert_eq!(doubled.limb_bytes(), (INLINE_LIMBS + 1) * 8);
    let scaled = max_inline.checked_mul(&BigUint::from(u64::MAX)).unwrap();
    assert_eq!(
        scaled.to_u64_digits(),
        reference_mul(&max_inline_limbs, &[u64::MAX])
    );
    assert_eq!(scaled.limb_bytes(), (INLINE_LIMBS + 1) * 8);

    let ones = biguint_from_limbs(&[1; INLINE_LIMBS]);
    let ones_twice = ones.checked_mul(&BigUint::from(2u64)).unwrap();
    assert_eq!(ones_twice.limb_bytes(), 0);
    assert_eq!(ones.checked_mul(&BigUint::ZERO).unwrap(), BigUint::ZERO);
    let ones_once = ones.checked_mul(&BigUint::ONE).unwrap();
    assert_eq!(ones_once, ones);
    assert_eq!(ones_once.limb_bytes(), 0);

    let shifted = biguint_from_limbs(&[1, 2, 3, 4, 5, 1]) << 1u32;
    assert_eq!(shifted.to_u64_digits(), vec![2, 4, 6, 8, 10, 2]);
    assert_eq!(shifted.limb_bytes(), expected_bytes(6));
    let shifted_carry = biguint_from_limbs(&[1, 2, 3, 4, 5, 1u64 << 63]) << 1u32;
    assert_eq!(shifted_carry.to_u64_digits(), vec![2, 4, 6, 8, 10, 0, 1]);
    assert_eq!(shifted_carry.limb_bytes(), expected_bytes(7));
    let shifted_word = biguint_from_limbs(&[1, 2]) << 64u32;
    assert_eq!(shifted_word.to_u64_digits(), vec![0, 1, 2]);
    assert_eq!(shifted_word.limb_bytes(), expected_bytes(3));

    let mul_cases = [vec![1, 2, 3], vec![u64::MAX; 4]];
    for a_limbs in &mul_cases {
        let a = biguint_from_limbs(a_limbs);
        let sqr = a.checked_sqr().unwrap();
        let sqr_digits = sqr.to_u64_digits();
        assert_eq!(sqr_digits, reference_mul(a_limbs, a_limbs));
        assert_eq!(sqr.limb_bytes(), expected_bytes(sqr_digits.len()));
        for b_limbs in &mul_cases {
            let b = biguint_from_limbs(b_limbs);
            let product = a.checked_mul(&b).unwrap();
            let digits = product.to_u64_digits();
            assert_eq!(digits, reference_mul(a_limbs, b_limbs));
            assert_eq!(product.limb_bytes(), expected_bytes(digits.len()));
        }
    }

    let min_heap = BigUint::ONE << (64 * INLINE_LIMBS) as u32;
    assert_eq!(min_heap.limb_bytes(), (INLINE_LIMBS + 1) * 8);
    let demoted = min_heap.checked_sub(&BigUint::ONE).unwrap();
    assert_eq!(demoted, max_inline);
    assert_eq!(demoted.limb_bytes(), 0);
    let shr_demoted = min_heap.checked_shr(1).unwrap();
    assert_eq!(shr_demoted.limb_bytes(), 0);
    assert_eq!(shr_demoted.bits(), (64 * INLINE_LIMBS) as u64);
    let shr_word = min_heap.checked_shr(64).unwrap();
    assert_eq!(shr_word.limb_bytes(), 0);
    assert_eq!(shr_word.to_u64_digits().len(), INLINE_LIMBS);
    let over_shift = min_heap
        .checked_shr((64 * (INLINE_LIMBS + 2)) as u64)
        .unwrap();
    assert_eq!(over_shift, BigUint::ZERO);
    assert_eq!(max_inline.checked_sub(&min_heap), Err(BigIntOverflow));
    assert_eq!(
        biguint_from_limbs(&[1, 2, 3]).checked_sub(&biguint_from_limbs(&[2, 2, 3])),
        Err(BigIntOverflow)
    );

    let hi_signed = BigInt::from(min_heap.clone());
    let mask = BigInt::from(max_inline.clone());
    let masked = hi_signed.checked_bitand(&mask).unwrap();
    assert_eq!(masked, BigInt::ZERO);
    assert_eq!(masked.magnitude().limb_bytes(), 0);
    let masked_small = (&hi_signed + &BigInt::from(0x55u64))
        .checked_bitand(&mask)
        .unwrap();
    assert_eq!(masked_small, BigInt::from(0x55u64));
    assert_eq!(masked_small.magnitude().limb_bytes(), 0);

    let a = -BigInt::from_u64_slice(Sign::Plus, &[1, 2, 3, 4, 5, 6]);
    let b = BigInt::from_u64_slice(Sign::Plus, &[u64::MAX, 0, u64::MAX, 0, u64::MAX, 0]);
    assert_eq!((&a & &b) ^ (&a | &b), &a ^ &b);
    assert_eq!(!&a, -&a - BigInt::ONE);

    let neg_cases: &[&[u64]] = &[
        &[9],
        &[1, 2, 3, 4],
        &[1, 2, 3, 4, 5, 6],
        &[1, 2, 3, 4, 5, 6, 7],
    ];
    for limbs in neg_cases {
        for sign in [Sign::Zero, Sign::Plus, Sign::Minus] {
            let v = BigInt::from_u64_slice(sign, limbs);
            assert_eq!(-v.clone(), -&v);
            assert_eq!(
                (-v.clone()).magnitude().limb_bytes(),
                v.magnitude().limb_bytes()
            );
        }
    }

    assert_eq!(BigUint::ZERO.multi_limbs(), None);
    assert_eq!(BigUint::from(u64::MAX).multi_limbs(), None);
    let multi_cases: &[&[u64]] = &[
        &[1, 2],
        &[1, 2, 3, 4],
        &[1, 2, 3, 4, 5, 6],
        &[1, 2, 3, 4, 5, 6, 7],
    ];
    for limbs in multi_cases {
        let value = biguint_from_limbs(limbs);
        assert_eq!(value.multi_limbs(), Some(*limbs));
    }
}

#[test]
fn inline_bigint_heap_accounting_and_gc() {
    let expected_bytes = |n: usize| if n <= INLINE_LIMBS { 0 } else { n * 8 };
    let mut heap = crate::heap::Heap::new();
    let mut hooks = crate::host::NoopHostHooks;
    let zero_value = BigInt::ZERO;
    let one_value = BigInt::from_u64_slice(Sign::Plus, &[7]);
    let four_value = BigInt::from_u64_slice(Sign::Plus, &[1, 2, 3, 4]);
    let six_value = BigInt::from_u64_slice(Sign::Plus, &[1, 2, 3, 4, 5, 6]);
    let seven_value = BigInt::from_u64_slice(Sign::Plus, &[1, 2, 3, 4, 5, 6, 7]);
    let twelve_value = BigInt::from_u64_slice(Sign::Plus, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    let zero_id = heap.alloc_bigint(zero_value.clone());
    let one_id = heap.alloc_bigint(one_value.clone());
    let four_id = heap.alloc_bigint(four_value.clone());
    let six_id = heap.alloc_bigint(six_value.clone());
    let seven_id = heap.alloc_bigint(seven_value.clone());
    let twelve_id = heap.alloc_bigint(twelve_value.clone());
    heap.roots.push(crate::value::Value::from_bigint(six_id));
    heap.roots.push(crate::value::Value::from_bigint(seven_id));
    assert_eq!(heap.bigint(six_id), Some(&six_value));
    assert_eq!(heap.bigint(seven_id), Some(&seven_value));
    assert_eq!(
        heap.bigint(six_id).unwrap().magnitude().limb_bytes(),
        expected_bytes(6)
    );
    assert_eq!(
        heap.bigint(seven_id).unwrap().magnitude().limb_bytes(),
        expected_bytes(7)
    );
    assert!(heap.miscounted().is_empty());

    crate::gc::collect(&mut heap, &[], &mut hooks);
    assert!(heap.miscounted().is_empty());
    assert_eq!(heap.bigint(six_id), Some(&six_value));
    assert_eq!(heap.bigint(seven_id), Some(&seven_value));
    assert_eq!(
        heap.bigint(six_id).unwrap().magnitude().limb_bytes(),
        expected_bytes(6)
    );
    assert_eq!(
        heap.bigint(seven_id).unwrap().magnitude().limb_bytes(),
        expected_bytes(7)
    );
    for id in [zero_id, one_id, four_id, twelve_id] {
        assert_eq!(heap.bigint(id), None);
    }

    assert!(heap.roots.pop().is_some());
    assert!(heap.roots.pop().is_some());
    crate::gc::collect(&mut heap, &[], &mut hooks);
    assert!(heap.bigints.is_empty());
    assert!(heap.miscounted().is_empty());
}
