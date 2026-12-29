// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure ECMA-262 BigInt arithmetic, bitwise, width, and conversion kernels.

use core::cmp::Ordering;
use alloc::string::String;
use alloc::vec::Vec;

use crate::bigint::{BigInt, BigIntOverflow, BigUint, MAX_BIGINT_BITS, Sign, try_vec_with_capacity};

use super::number_ops::{
    decode_positive, is_js_whitespace, parse_bigint_digits, strip_radix_prefix, strip_sign,
    valid_bigint_digits,
};
use crate::builtins::bigint_div::{self, DivisionScratch};
use crate::error::{ErrorKind, JsError, range_error};
use crate::platform::math;
use crate::value::BigIntId;
use crate::vm::Vm;

const MAX_BIGINT_MESSAGE: &str = "Maximum BigInt size exceeded";

pub(crate) fn overflow_error() -> JsError {
    range_error(MAX_BIGINT_MESSAGE)
}

/// Adds two BigInts.
pub fn add(x: &BigInt, y: &BigInt) -> Result<BigInt, JsError> {
    x.checked_add(y).map_err(|_| overflow_error())
}

/// Subtracts two BigInts.
pub fn sub(x: &BigInt, y: &BigInt) -> Result<BigInt, JsError> {
    x.checked_sub(y).map_err(|_| overflow_error())
}

/// Multiplies two BigInts.
pub fn mul(x: &BigInt, y: &BigInt) -> Result<BigInt, JsError> {
    x.checked_mul(y).map_err(|_| overflow_error())
}

/// Divides two BigInts, truncating toward zero.
pub(crate) fn div(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
) -> Result<BigInt, JsError> {
    if y == &BigInt::ZERO {
        return Err(range_error("BigInt division by zero"));
    }
    bigint_div::try_div(scratch, x, y).map_err(|_| overflow_error())
}

/// Returns the remainder of BigInt division.
pub(crate) fn rem(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
) -> Result<BigInt, JsError> {
    if y == &BigInt::ZERO {
        return Err(range_error("BigInt division by zero"));
    }
    bigint_div::try_rem(scratch, x, y).map_err(|_| overflow_error())
}

/// Computes `base ** exponent`; negative exponents throw a RangeError.
pub fn pow(base: &BigInt, exponent: &BigInt) -> Result<BigInt, JsError> {
    if exponent.sign() == Sign::Minus {
        return Err(range_error("BigInt negative exponent"));
    }
    if exponent.sign() == Sign::Zero {
        return Ok(BigInt::ONE);
    }
    if base.sign() == Sign::Zero {
        return Ok(BigInt::ZERO);
    }
    if base == &BigInt::ONE {
        return Ok(BigInt::ONE);
    }
    if base == &BigInt::NEG_ONE {
        return Ok(if exponent.bit(0) {
            BigInt::NEG_ONE
        } else {
            BigInt::ONE
        });
    }
    let Some(exp) = u32::try_from(exponent.magnitude()).ok() else {
        return Err(overflow_error());
    };
    base.checked_pow(exp).map_err(|_| overflow_error())
}

/// Bitwise AND of two BigInts.
pub fn checked_and(x: &BigInt, y: &BigInt) -> Result<BigInt, JsError> {
    x.checked_bitand(y).map_err(|_| overflow_error())
}

/// Bitwise OR of two BigInts.
pub fn checked_or(x: &BigInt, y: &BigInt) -> Result<BigInt, JsError> {
    x.checked_bitor(y).map_err(|_| overflow_error())
}

/// Bitwise XOR of two BigInts.
pub fn checked_xor(x: &BigInt, y: &BigInt) -> Result<BigInt, JsError> {
    x.checked_bitxor(y).map_err(|_| overflow_error())
}

/// Bitwise NOT (two's-complement complement) of a BigInt.
pub fn checked_not(x: &BigInt) -> Result<BigInt, JsError> {
    x.checked_not().map_err(|_| overflow_error())
}

/// Shifts a BigInt left; a negative amount shifts right.
pub fn shl(x: &BigInt, shift: &BigInt) -> Result<BigInt, JsError> {
    shift_common(x, shift, false)
}

/// Shifts a BigInt right; a negative amount shifts left.
pub fn shr(x: &BigInt, shift: &BigInt) -> Result<BigInt, JsError> {
    shift_common(x, shift, true)
}

fn shift_common(x: &BigInt, amount: &BigInt, right: bool) -> Result<BigInt, JsError> {
    if x.sign() == Sign::Zero {
        return Ok(BigInt::ZERO);
    }
    if amount.sign() == Sign::Zero {
        return Ok(x.clone());
    }
    let left = (amount.sign() != Sign::Minus) != right;
    if left {
        shl_by_magnitude(x, amount.magnitude())
    } else {
        shr_by_magnitude(x, amount.magnitude())
    }
}

fn shl_by_magnitude(x: &BigInt, amount: &BigUint) -> Result<BigInt, JsError> {
    let Some(shift) = u64::try_from(amount).ok() else {
        return Err(overflow_error());
    };
    x.checked_shl(shift).map_err(|_| overflow_error())
}

fn shr_by_magnitude(x: &BigInt, amount: &BigUint) -> Result<BigInt, JsError> {
    let shift = u64::try_from(amount).ok().filter(|&shift| shift < x.bits());
    let Some(shift) = shift else {
        return Ok(if x.sign() == Sign::Minus {
            BigInt::NEG_ONE
        } else {
            BigInt::ZERO
        });
    };
    x.checked_shr(shift).map_err(|_| overflow_error())
}

/// Wraps a BigInt to the signed `bits`-wide integer range.
pub fn as_int_n(bits: u32, value: &BigInt) -> Result<BigInt, JsError> {
    wrap_bits(bits, value, true)
}

/// Wraps a BigInt to the unsigned `bits`-wide integer range.
pub fn as_uint_n(bits: u32, value: &BigInt) -> Result<BigInt, JsError> {
    wrap_bits(bits, value, false)
}

fn wrap_bits(bits: u32, value: &BigInt, signed: bool) -> Result<BigInt, JsError> {
    if bits == 0 {
        return Ok(BigInt::ZERO);
    }
    let unchanged = if signed {
        value.bits() < u64::from(bits)
    } else {
        value.sign() != Sign::Minus && value.bits() <= u64::from(bits)
    };
    if unchanged {
        return Ok(value.clone());
    }
    if u64::from(bits) > MAX_BIGINT_BITS {
        return Err(overflow_error());
    }
    let low = BigInt::from(low_bits(value, bits).map_err(|_| overflow_error())?);
    if signed && low.bit(u64::from(bits - 1)) {
        let mut digits = low_digits(low.magnitude(), bits).map_err(|_| overflow_error())?;
        twos_complement(&mut digits, bits);
        return Ok(BigInt::from_biguint(
            Sign::Minus,
            BigUint::from_u64_vec(digits),
        ));
    }
    Ok(low)
}

/// The value modulo `2 ** bits`, without a division.
fn low_bits(value: &BigInt, bits: u32) -> Result<BigUint, BigIntOverflow> {
    let mut digits = low_digits(value.magnitude(), bits)?;
    if value.sign() == Sign::Minus && digits.iter().any(|&limb| limb != 0) {
        twos_complement(&mut digits, bits);
    }
    Ok(BigUint::from_u64_vec(digits))
}

fn low_digits(magnitude: &BigUint, bits: u32) -> Result<Vec<u64>, BigIntOverflow> {
    let words = bits.div_ceil(64) as usize;
    let mut digits = try_vec_with_capacity(words)?;
    magnitude.with_u64_limbs(|src| digits.extend(src.iter().take(words).copied()));
    digits.resize(words, 0);
    mask_top(&mut digits, bits);
    Ok(digits)
}

fn mask_top(digits: &mut [u64], bits: u32) {
    if !bits.is_multiple_of(64) {
        let last = digits.len() - 1;
        digits[last] &= (1u64 << (bits % 64)) - 1;
    }
}

fn twos_complement(digits: &mut [u64], bits: u32) {
    for limb in digits.iter_mut() {
        *limb = !*limb;
    }
    mask_top(digits, bits);
    let mut carry = true;
    for limb in digits.iter_mut() {
        let (sum, wrapped) = limb.overflowing_add(u64::from(carry));
        *limb = sum;
        carry = wrapped;
        if !carry {
            break;
        }
    }
}

/// Digits per limb-multiply chunk for the radix conversion loops.
const fn chunk_digits(radix: u8) -> u64 {
    let mut base = 1u32;
    let mut digits = 0u64;
    while let Some(next) = base.checked_mul(radix as u32) {
        base = next;
        digits += 1;
    }
    if digits == 0 { 1 } else { digits }
}

/// Upper bound on the limb-times-chunk work of formatting `value` in `radix`.
#[optimize(size)]
pub(crate) fn format_work(value: &BigInt, radix: u8) -> u64 {
    if !(2..=36).contains(&radix) || radix.is_power_of_two() {
        return 0;
    }
    let bits = value.bits();
    if bits == 0 {
        return 0;
    }
    let limbs = bits.div_ceil(64);
    let chunks = bits.div_ceil(chunk_digits(radix));
    limbs.saturating_mul(chunks)
}

/// Upper bound on the limb-times-chunk work of parsing `len` digits in `radix`.
fn parse_work(len: usize, radix: u8) -> u64 {
    if !(2..=36).contains(&radix) || radix.is_power_of_two() || (radix == 10 && len <= 18) {
        return 0;
    }
    let len = len as u64;
    let bits_per_digit = u64::from(32 - u32::from(radix - 1).leading_zeros());
    let limbs = len.saturating_mul(bits_per_digit).div_ceil(64).max(1);
    let chunks = len.div_ceil(chunk_digits(radix)).max(1);
    limbs.saturating_mul(chunks)
}

fn parse_ecma(
    raw: &str,
    charge: impl FnOnce(u64) -> Result<(), JsError>,
) -> Result<Option<BigInt>, JsError> {
    let trimmed = raw.trim_matches(is_js_whitespace);
    if trimmed.is_empty() {
        return Ok(Some(BigInt::ZERO));
    }
    let (negative, rest) = strip_sign(trimmed);
    let signed = rest.len() != trimmed.len();
    if rest.is_empty() {
        return Ok(None);
    }
    let (radix, digits) = match strip_radix_prefix(rest) {
        Some(_) if signed => return Ok(None),
        Some(prefix) => prefix,
        None => (10, rest),
    };
    if !valid_bigint_digits(digits, radix) {
        return Ok(None);
    }
    charge(parse_work(digits.len(), radix))?;
    let parsed = parse_bigint_digits(digits, radix).map_err(|_| overflow_error())?;
    let Some(magnitude) = parsed else {
        return Ok(None);
    };
    Ok(Some(if negative { -magnitude } else { magnitude }))
}

/// Parses a `StringToBigInt` literal, charging the fuel its quadratic parse needs first.
pub fn from_str_ecma_checked(vm: &mut Vm, raw: &str) -> Result<Option<BigInt>, JsError> {
    parse_ecma(raw, |work| vm.charge_work(work))
}

/// Parses a `StringToBigInt` literal, returning `None` on syntax or size errors.
pub fn from_str_ecma(raw: &str) -> Option<BigInt> {
    parse_ecma(raw, |_| Ok(())).ok().flatten()
}

/// Formats a BigInt using lowercase digits in the given radix.
pub fn to_string_radix(value: &BigInt, radix: u8) -> Result<String, JsError> {
    if !(2..=36).contains(&radix) {
        return Err(range_error(
            "radix must be an integer at least 2 and no greater than 36",
        ));
    }
    value
        .try_to_str_radix(u32::from(radix))
        .map_err(|_| overflow_error())
}

/// Formats the BigInt `id` in `radix`.
pub(crate) fn bigint_to_string(vm: &mut Vm, id: BigIntId, radix: u8) -> Result<String, JsError> {
    let invalid = || JsError::new(ErrorKind::TypeError, "invalid BigInt value");
    let big = vm.heap.bigint(id).ok_or_else(invalid)?;
    to_string_radix(big, radix)
}

/// Divides `magnitude` by `2 ** shift`, rounding the quotient to nearest, ties to even.
#[inline]
pub(crate) fn round_shifted(magnitude: &BigUint, shift: u64) -> u64 {
    let shifted = magnitude >> shift;
    let mut quotient = shifted.low_u64();
    let remainder = magnitude - (&shifted << shift);
    let half = BigUint::from(1u8) << (shift - 1);
    if remainder > half || (remainder == half && (quotient & 1) == 1) {
        quotient += 1;
    }
    quotient
}

/// Converts a BigInt to the nearest Number value, rounding ties to even.
pub fn to_f64(value: &BigInt) -> f64 {
    if value.sign() == Sign::Zero {
        return 0.0;
    }
    let negative = value.sign() == Sign::Minus;
    let magnitude = value.magnitude();
    let sign_mask = if negative { 1u64 << 63 } else { 0 };
    let bits = magnitude.bits();
    if bits > 1024 {
        return if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if bits <= 53 {
        let small = magnitude.low_u64();
        let value = small as f64;
        return if negative { -value } else { value };
    }
    let mut shift = bits - 53;
    let mut quotient = round_shifted(magnitude, shift);
    if quotient == (1u64 << 53) {
        quotient >>= 1;
        shift += 1;
    }
    let exponent_field = shift + 1075;
    if exponent_field >= 2047 {
        return if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    f64::from_bits(sign_mask | (exponent_field << 52) | (quotient & ((1u64 << 52) - 1)))
}

/// Converts an integral finite Number to the BigInt of the same value.
/// Fractions and non-finite Numbers have no such BigInt and yield `None`.
pub fn from_f64_exact(number: f64) -> Option<BigInt> {
    if !number.is_finite() || math::fract(number) != 0.0 {
        return None;
    }
    if number == 0.0 {
        return Some(BigInt::ZERO);
    }
    let (mantissa, exponent) = decode_positive(number.abs());
    let magnitude = if exponent >= 0 {
        BigInt::from(mantissa).checked_shl(exponent as u64).ok()?
    } else {
        BigInt::from(mantissa >> (-exponent) as u32)
    };
    Some(if number < 0.0 { -magnitude } else { magnitude })
}

/// Compares a BigInt with a Number by exact value; `to_f64` rounds past 2^53 and to infinity.
/// A NaN Number is unordered, and the infinities lie beyond every BigInt.
pub fn cmp_f64(value: &BigInt, number: f64) -> Option<Ordering> {
    if number.is_nan() {
        return None;
    }
    if number.is_infinite() {
        return Some(if number > 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    let floor = math::floor(number);
    let order = value.cmp(&from_f64_exact(floor)?);
    if order.is_eq() && floor < number {
        return Some(Ordering::Less);
    }
    Some(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    fn int(text: &str) -> BigInt {
        from_str_ecma(text).expect("valid BigInt literal")
    }

    #[test]
    fn arithmetic_and_division_errors() {
        let mut scratch = DivisionScratch::default();
        assert_eq!(add(&int("10000"), &int("1000")).unwrap(), int("11000"));
        assert_eq!(sub(&int("10000"), &int("1000")).unwrap(), int("9000"));
        assert_eq!(
            mul(&int("123456789"), &int("102030")).unwrap(),
            int("12596296181670")
        );
        assert_eq!(
            div(&mut scratch, &int("15001"), &int("50")).unwrap(),
            int("300")
        );
        assert_eq!(
            div(&mut scratch, &int("15001"), &int("-50")).unwrap(),
            int("-300")
        );
        assert_eq!(
            rem(&mut scratch, &int("-15007"), &int("10")).unwrap(),
            int("-7")
        );
        assert_eq!(
            div(&mut scratch, &int("1"), &int("0")).unwrap_err().kind,
            ErrorKind::RangeError
        );
        assert_eq!(
            rem(&mut scratch, &int("1"), &int("0")).unwrap_err().kind,
            ErrorKind::RangeError
        );
    }

    #[test]
    fn exponentiation_follows_ecma() {
        assert_eq!(
            pow(&int("100"), &int("10")).unwrap(),
            int("100000000000000000000")
        );
        assert_eq!(pow(&int("0"), &int("0")).unwrap(), int("1"));
        assert_eq!(pow(&int("0"), &int("5")).unwrap(), int("0"));
        assert_eq!(
            pow(&int("1"), &int("999999999999999999999")).unwrap(),
            int("1")
        );
        assert_eq!(pow(&int("-1"), &int("3")).unwrap(), int("-1"));
        assert_eq!(pow(&int("-1"), &int("2")).unwrap(), int("1"));
        assert_eq!(
            pow(&int("-2"), &int("127")).unwrap(),
            -(BigInt::from(1u8) << 127u32)
        );
        assert_eq!(
            pow(&int("10"), &int("-10")).unwrap_err().kind,
            ErrorKind::RangeError
        );
        assert_eq!(
            pow(&int("1000"), &int("1000000000000000"))
                .unwrap_err()
                .kind,
            ErrorKind::RangeError
        );
    }

    #[test]
    fn bitwise_ops_use_twos_complement() {
        assert_eq!(checked_and(&int("-5"), &int("3")).unwrap(), int("3"));
        assert_eq!(checked_or(&int("-5"), &int("2")).unwrap(), int("-5"));
        assert_eq!(checked_xor(&int("-5"), &int("3")).unwrap(), int("-8"));
        assert_eq!(checked_not(&int("5")).unwrap(), int("-6"));
        assert_eq!(checked_not(&int("-5")).unwrap(), int("4"));
        assert_eq!(checked_not(&int("0")).unwrap(), int("-1"));
        assert_eq!(
            checked_and(&int("-1"), &int("9007199254740991")).unwrap(),
            int("9007199254740991")
        );
        assert_eq!(
            checked_or(&int("-1"), &int("9007199254740991")).unwrap(),
            int("-1")
        );
        assert_eq!(checked_xor(&int("-1"), &int("-1")).unwrap(), int("0"));
        assert_eq!(checked_and(&int("-5"), &int("-3")).unwrap(), int("-7"));
        assert_eq!(checked_or(&int("-5"), &int("-3")).unwrap(), int("-1"));
        assert_eq!(checked_xor(&int("-5"), &int("-3")).unwrap(), int("6"));
        let big = BigInt::from(1u8) << 100u32;
        assert_eq!(
            checked_and(&(-big.clone()), &(big.clone() - BigInt::ONE)).unwrap(),
            BigInt::ZERO
        );
    }

    #[test]
    fn oversized_results_reject_before_charging_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(50_000_000);
        for source in [
            "2n ** 4294967295n",
            "let x = 1n << 600000000n; x * x",
            "1n << 9223372036854775807n",
        ] {
            let error = engine.eval_script(source).expect_err("oversized result");
            assert_eq!(error.kind, ErrorKind::RangeError, "{source}");
            assert_eq!(error.message, "Maximum BigInt size exceeded", "{source}");
        }
        let error = engine
            .eval_script(r#"BigInt("1" + "z".repeat(1000000))"#)
            .expect_err("invalid digits");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
    }

    #[test]
    fn shifts_follow_ecma_limits() {
        assert_eq!(shl(&int("8"), &int("2")).unwrap(), int("32"));
        assert_eq!(shr(&int("8"), &int("2")).unwrap(), int("2"));
        assert_eq!(shl(&int("8"), &int("0")).unwrap(), int("8"));
        assert_eq!(shr(&int("8"), &int("0")).unwrap(), int("8"));
        assert_eq!(shr(&int("-1000"), &int("1")).unwrap(), int("-500"));
        assert_eq!(
            shr(&int("-1000"), &int("1000000000000000")).unwrap(),
            int("-1")
        );
        assert_eq!(
            shr(&int("1000"), &int("1000000000000000")).unwrap(),
            int("0")
        );
        assert_eq!(shr(&int("0"), &int("1000000000000000")).unwrap(), int("0"));
        assert_eq!(shl(&int("0"), &int("1000000000000000")).unwrap(), int("0"));
        assert_eq!(
            shl(&int("1000"), &int("-1000000000000000")).unwrap(),
            int("0")
        );
        assert_eq!(
            shl(&int("-1000"), &int("-1000000000000000")).unwrap(),
            int("-1")
        );
        assert_eq!(shl(&int("0"), &int("-1000000000000000")).unwrap(), int("0"));
        assert_eq!(
            shl(&int("1000"), &int("1000000000000000"))
                .unwrap_err()
                .kind,
            ErrorKind::RangeError
        );
        assert_eq!(
            shr(&int("1000"), &int("-1000000000000000"))
                .unwrap_err()
                .kind,
            ErrorKind::RangeError
        );
        assert_eq!(
            shl(&int("-1"), &int("127")).unwrap(),
            -(BigInt::from(1u8) << 127u32)
        );
        assert_eq!(shr(&int("-1"), &int("128")).unwrap(), int("-1"));
    }

    #[test]
    fn width_wrapping_matches_ecma() {
        assert_eq!(as_int_n(0, &int("1")).unwrap(), int("0"));
        assert_eq!(as_int_n(1, &int("1")).unwrap(), int("-1"));
        assert_eq!(as_int_n(3, &int("10")).unwrap(), int("2"));
        assert_eq!(as_int_n(2, &int("0")).unwrap(), int("0"));
        assert_eq!(
            as_int_n(2, &int("-123456789012345678901")).unwrap(),
            int("-1")
        );
        assert_eq!(
            as_int_n(2, &int("-123456789012345678900")).unwrap(),
            int("0")
        );
        assert_eq!(
            as_int_n(2, &int("123456789012345678901")).unwrap(),
            int("1")
        );
        assert_eq!(
            as_int_n(64, &int("18446744073709551615")).unwrap(),
            int("-1")
        );
        assert_eq!(
            as_int_n(64, &int("9223372036854775808")).unwrap(),
            int("-9223372036854775808")
        );
        assert_eq!(
            as_int_n(
                200,
                &int("0xcffffffffffffffffffffffffffffffffffffffffffffffffff")
            )
            .unwrap(),
            int("-1")
        );
        assert_eq!(
            as_int_n(
                200,
                &int("0xc89e081df68b65fedb32cffea660e55df9605650a603ad5fc54")
            )
            .unwrap(),
            int("-741470203160010616172516490008037905920749803227695190508460")
        );
        assert_eq!(as_uint_n(0, &int("-2")).unwrap(), int("0"));
        assert_eq!(as_uint_n(1, &int("-3")).unwrap(), int("1"));
        assert_eq!(as_uint_n(1, &int("-2")).unwrap(), int("0"));
        assert_eq!(as_uint_n(1, &int("3")).unwrap(), int("1"));
        assert_eq!(
            as_uint_n(64, &int("-1")).unwrap(),
            int("18446744073709551615")
        );
        assert_eq!(
            as_uint_n(64, &int("18446744073709551615")).unwrap(),
            int("18446744073709551615")
        );
        assert_eq!(
            as_uint_n(1, &int("-123456789012345678901")).unwrap(),
            int("1")
        );
        assert_eq!(
            as_uint_n(
                200,
                &int("0xbffffffffffffffffffffffffffffffffffffffffffffffffff")
            )
            .unwrap(),
            int("1606938044258990275541962092341162602522202993782792835301375")
        );
    }

    #[test]
    fn width_ops_reject_oversized_bits() {
        assert_eq!(
            as_uint_n(u32::MAX, &int("-1")).unwrap_err().kind,
            ErrorKind::RangeError
        );
        assert_eq!(
            as_uint_n(1_073_741_761, &int("-1")).unwrap_err().kind,
            ErrorKind::RangeError
        );
        assert_eq!(as_uint_n(1u32 << 31, &int("5")).unwrap(), int("5"));
        assert_eq!(as_int_n(u32::MAX, &int("-1")).unwrap(), int("-1"));
        assert_eq!(as_int_n(1u32 << 31, &int("-1")).unwrap(), int("-1"));
        let error = crate::eval_fresh("BigInt.asUintN(4294967295, -1n)").expect_err("width");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }

    #[test]
    fn parsing_and_formatting_strings() {
        assert_eq!(from_str_ecma(""), Some(int("0")));
        assert_eq!(from_str_ecma("   "), Some(int("0")));
        assert_eq!(from_str_ecma(" 42 "), Some(int("42")));
        assert_eq!(from_str_ecma("+42"), Some(int("42")));
        assert_eq!(from_str_ecma("-0"), Some(int("0")));
        assert_eq!(from_str_ecma("0b101010"), Some(int("42")));
        assert_eq!(from_str_ecma("0o52"), Some(int("42")));
        assert_eq!(from_str_ecma("0x2A"), Some(int("42")));
        assert_eq!(from_str_ecma("010"), Some(int("10")));
        for invalid in [
            "-0x1", "+0x1", "0b2", "0o8", "1.5", "1e3", "10n", "-", "0x", "1_0",
        ] {
            assert_eq!(from_str_ecma(invalid), None, "should reject {invalid}");
        }
        assert_eq!(to_string_radix(&int("1000"), 10).unwrap(), "1000");
        assert_eq!(to_string_radix(&int("1000"), 2).unwrap(), "1111101000");
        assert_eq!(to_string_radix(&int("255"), 16).unwrap(), "ff");
        assert_eq!(to_string_radix(&int("-255"), 36).unwrap(), "-73");
        assert_eq!(
            to_string_radix(&int("10"), 1).unwrap_err().kind,
            ErrorKind::RangeError
        );
        assert_eq!(
            to_string_radix(&int("10"), 37).unwrap_err().kind,
            ErrorKind::RangeError
        );
    }

    #[test]
    fn to_f64_rounds_exactly() {
        assert_eq!(to_f64(&int("0")), 0.0);
        assert_eq!(to_f64(&int("42")), 42.0);
        assert_eq!(to_f64(&int("9007199254740991")), 9007199254740991.0);
        assert_eq!(to_f64(&int("9007199254740992")), 9007199254740992.0);
        assert_eq!(to_f64(&int("9007199254740993")), 9007199254740992.0);
        assert_eq!(to_f64(&int("9007199254740995")), 9007199254740996.0);
        assert_eq!(to_f64(&int("18446744073709551615")), 18446744073709551616.0);
        assert_eq!(to_f64(&int("-9223372036854775808")), -9223372036854775808.0);
        assert_eq!(to_f64(&int("-9223372036854775809")), -9223372036854775808.0);
        assert_eq!(
            to_f64(&int("1000000000000000000000000000000000")),
            999999999999999945575230987042816.0
        );
        assert_eq!(
            to_f64(&int("0xffffffffffffffffffffffffffffffff")),
            340282366920938463463374607431768211456.0
        );
        let huge = BigInt::from(1u8) << 2000u32;
        assert_eq!(to_f64(&huge), f64::INFINITY);
        assert_eq!(to_f64(&(-huge)), f64::NEG_INFINITY);
        let max_finite_plus = (BigInt::from(1u8) << 1024u32) - (BigInt::from(1u8) << 970u32);
        assert_eq!(to_f64(&max_finite_plus), f64::INFINITY);
    }

    const MIXED_COMPARE_CASES: &str = r#"
false: 2n ** 53n + 1n == 2 ** 53
false: 2 ** 53 == 2n ** 53n + 1n
true: 2n ** 53n == 2 ** 53
true: 2 ** 53 != 2n ** 53n - 1n
true: 9007199254740992n == 9007199254740993
false: 9007199254740993 == 9007199254740993n
true: 2n ** 1023n == 2 ** 1023
false: 2 ** 1023 == 2n ** 1023n + 1n
true: 2n ** 1024n - 2n ** 971n == Number.MAX_VALUE
false: 2n ** 1024n - 2n ** 970n == Infinity
false: 1n == 1.5
false: 1.5 == 1n
true: 0n == -0
true: -0 == 0n
false: 1n == NaN
false: NaN == 1n
false: 10n ** 400n == Infinity
false: Infinity == 10n ** 400n
false: -(10n ** 400n) == -Infinity
false: 0n == null
false: undefined == 0n
true: 1n == true
true: false == 0n
true: 1n == "1"
true: "1" == 1n
true: 0n == ""
true: " \n" == 0n
false: 1n == "1.0"
false: "1.5" == 1n
false: 1n == "1n"
true: "0x1" == 1n
false: "x" == 0n
true: 9007199254740993n == "9007199254740993"
false: "9007199254740992" == 9007199254740993n
true: 1n == { valueOf() { return 1; } }
true: 2n ** 53n + 1n > 2 ** 53
true: 2 ** 53 < 2n ** 53n + 1n
false: 2n ** 53n + 1n <= 2 ** 53
false: 2 ** 53 >= 2n ** 53n + 1n
true: 2n ** 53n - 1n < 2 ** 53
true: 2 ** 53 > 2n ** 53n - 1n
true: 1n < 1.5
true: 1.5 > 1n
true: 2n > 1.5
true: -1n > -1.5
true: -2n < -1.5
false: 1n < 1
true: 1n <= 1
false: -1.5 >= -1n
true: 0n <= -0
false: 0n < -0
true: -0 >= 0n
false: 1n < NaN
false: 1n >= NaN
false: NaN <= 1n
false: NaN > 1n
true: 10n ** 400n < Infinity
false: 10n ** 400n >= Infinity
true: Infinity > 10n ** 400n
true: -(10n ** 400n) > -Infinity
false: -Infinity >= -(10n ** 400n)
true: 2n ** 1024n > Number.MAX_VALUE
false: 2n ** 1024n - 2n ** 971n > Number.MAX_VALUE
true: Number.MAX_VALUE < 2n ** 1024n - 2n ** 970n
true: 1n < "2"
true: "2" > 1n
false: 1n < "1.5"
false: 1n >= "1.5"
false: "1.5" > 1n
false: "1.5" <= 1n
false: 1n < "x"
false: "x" >= 1n
true: "" < 1n
true: 9007199254740992n < "9007199254740993"
true: "9007199254740993" > 9007199254740992n
true: 0n < "0x1"
true: -1n < "-0"
true: 0n <= null
true: null >= 0n
true: -1n < null
false: 0n < undefined
false: undefined >= 0n
true: 1n > false
true: true <= 1n
"#;

    #[test]
    fn mixed_compare_operators_are_exact() {
        let cases: Vec<(&str, &str)> = MIXED_COMPARE_CASES
            .lines()
            .filter_map(|line| line.split_once(": "))
            .collect();
        let list: Vec<String> = cases.iter().map(|(_, expr)| format!("({expr})")).collect();
        let source = format!("[{}].join()", list.join(", "));
        let output = crate::eval_fresh(&source).expect("mixed comparisons");
        assert_eq!(output.split(',').count(), cases.len());
        let failures: Vec<&str> = cases
            .iter()
            .zip(output.split(','))
            .filter(|((expected, _), actual)| expected != actual)
            .map(|((_, expr), _)| *expr)
            .collect();
        assert!(failures.is_empty(), "mismatched: {failures:?}");
    }
}
