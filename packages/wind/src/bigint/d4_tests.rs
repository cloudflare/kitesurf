// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;

use super::*;

#[test]
fn bit_cap_matches_v8_and_rejects_over_limit() {
    assert_eq!(MAX_BIGINT_BITS, (1u64 << 30) - 64);
    assert!(check_bits(MAX_BIGINT_BITS).is_ok());
    assert_eq!(check_bits(MAX_BIGINT_BITS + 1), Err(BigIntOverflow));
    assert_eq!(check_bits_within(17, 16), Err(BigIntOverflow));
}
#[test]
fn bitwise_and_not_overflow_is_fallible_at_small_limit() {
    let max16 = BigInt::from(0xFFFFu32);
    let neg_one = BigInt::NEG_ONE;
    assert_eq!(max16.checked_not_within(16), Err(BigIntOverflow));
    assert_eq!(max16.checked_not_within(17), Ok(BigInt::from(-65536i32)));
    let xor = |a, b| a ^ b;
    assert_eq!(
        max16.checked_bitwise_within(&neg_one, xor, 16),
        Err(BigIntOverflow)
    );
    assert_eq!(
        max16.checked_bitwise_within(&neg_one, xor, 17),
        Ok(BigInt::from(-65536i32))
    );
    assert_eq!(
        BigInt::from(0x7FFFu32).checked_bitwise_within(&neg_one, xor, 16),
        Ok(BigInt::from(-32768i32))
    );
    assert_eq!(
        BigInt::from(5u8).checked_not_within(16),
        Ok(BigInt::from(-6i8))
    );
}

#[test]
fn pow_2_to_2000000_keeps_full_cap() {
    let source = "((2n ** 2000000n).toString(16).length - 1) * 4 + 1";
    assert_eq!(crate::eval_fresh(source).unwrap(), "2000001");
    assert_eq!(
        crate::eval_fresh("2n ** 2000000n === 1n << 2000000n").unwrap(),
        "true"
    );
}

#[cfg(feature = "intl")]
#[test]
fn intl_number_format_formats_small_bigint() {
    assert_eq!(
        crate::eval_fresh("new Intl.NumberFormat('en-US').format(1234n)").unwrap(),
        "1,234"
    );
}

#[test]
fn bigint_property_key_of_two_thousand_digits_works() {
    let digits = "1".repeat(2000);
    let source = format!("Object.keys({{ {digits}n: 7 }})[0]");
    assert_eq!(crate::eval_fresh(&source).unwrap(), digits);
    let hex = "f".repeat(2000);
    let source = format!("Object.keys({{ 0x{hex}n: 7 }})[0] === (0x{hex}n).toString()");
    assert_eq!(crate::eval_fresh(&source).unwrap(), "true");
}
