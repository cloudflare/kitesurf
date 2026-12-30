// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure ECMA-262 Number formatting, parsing, and coercion kernels.

#[cfg(not(any(feature = "local-number-formatters", feature = "host-delegation")))]
compile_error!("Number formatting needs local-number-formatters or host-delegation");

use alloc::borrow::ToOwned;
use alloc::string::String;
#[cfg(feature = "local-number-formatters")]
use alloc::format;
#[cfg(feature = "local-number-formatters")]
use alloc::string::ToString;
#[cfg(feature = "local-number-formatters")]
use alloc::vec::Vec;

use crate::bigint::{BigInt, BigIntOverflow};
use crate::platform::math;
#[cfg(feature = "local-number-formatters")]
use crate::bigint::BigUint;

use super::bigint_ops::to_f64;
#[cfg(feature = "local-number-formatters")]
use crate::error::{ErrorKind, JsError};

mod digits;
mod schubfach;
pub(crate) use digits::{DIGIT_PAIRS, FIXED_DIGITS, INT_DIGITS, int_digits, short_fixed};
pub(crate) use schubfach::format_f64_ecma;

#[cfg(feature = "local-number-formatters")]
const MAX_DIGITS: u32 = 100;

#[cfg(feature = "local-number-formatters")]
fn range_error(message: &'static str) -> JsError {
    JsError::new(ErrorKind::RangeError, message)
}

pub(super) fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// Converts a Number to `Number.prototype.toString(radix)` form.
pub fn number_to_string(value: f64, radix: u8) -> String {
    assert!((2..=36).contains(&radix), "radix must be between 2 and 36");
    if radix == 10 {
        // An integer in the range of an i32 needs no table and no floating-point conversion.
        let int = value as i32;
        if f64::from(int) == value {
            let mut buffer = [0; INT_DIGITS];
            return String::from_utf8_lossy(int_digits(int, 10, &mut buffer)).into_owned();
        }
        let mut buffer = [0u8; 25];
        let len = format_f64_ecma(value, &mut buffer);
        return core::str::from_utf8(&buffer[..len])
            .unwrap_or_default()
            .to_owned();
    }
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if !value.is_finite() {
        return if value < 0.0 { "-Infinity" } else { "Infinity" }.to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    format_radix(value, radix)
}

#[cfg(not(feature = "local-number-formatters"))]
fn format_radix(_value: f64, _radix: u8) -> String {
    unreachable!("radix formatting needs local-number-formatters or host-delegation")
}

#[cfg(feature = "local-number-formatters")]
fn format_radix(value: f64, radix: u8) -> String {
    let negative = value.is_sign_negative();
    let value = value.abs();
    let mut integer = math::floor(value);
    let fraction = value - integer;
    let mut delta = 0.5 * (next_up(value) - value);
    let min_positive = f64::from_bits(1);
    if delta < min_positive {
        delta = min_positive;
    }
    let (frac_digits, carry) = format_fraction(radix, fraction, delta);
    if carry {
        integer += 1.0;
    }
    let int_digits = format_integer_digits(integer, radix);
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    for digit in int_digits {
        out.push(char::from(digit_char(digit)));
    }
    if !frac_digits.is_empty() {
        out.push('.');
        for digit in frac_digits {
            out.push(char::from(digit_char(digit)));
        }
    }
    out
}

#[cfg(feature = "local-number-formatters")]
fn next_up(value: f64) -> f64 {
    if value == f64::MAX {
        return value;
    }
    f64::from_bits(value.to_bits() + 1)
}

#[cfg(feature = "local-number-formatters")]
fn format_fraction(radix: u8, mut fraction: f64, mut delta: f64) -> (Vec<u8>, bool) {
    let radix_f = f64::from(radix);
    let mut digits = Vec::new();
    if fraction < delta {
        return (digits, false);
    }
    loop {
        fraction *= radix_f;
        delta *= radix_f;
        let digit = fraction as u32;
        digits.push(digit as u8);
        fraction -= f64::from(digit);
        let round = fraction + delta > 1.0
            && (fraction > 0.5 || ((fraction - 0.5).abs() < f64::EPSILON && digit & 1 != 0));
        if round {
            let carry = round_up_fraction(&mut digits, radix);
            return (digits, carry);
        }
        if fraction < delta {
            return (digits, false);
        }
    }
}

#[cfg(feature = "local-number-formatters")]
fn round_up_fraction(digits: &mut Vec<u8>, radix: u8) -> bool {
    loop {
        let Some(last) = digits.last_mut() else {
            return true;
        };
        if *last + 1 < radix {
            *last += 1;
            return false;
        }
        digits.pop();
    }
}

#[cfg(feature = "local-number-formatters")]
fn format_integer_digits(mut integer: f64, radix: u8) -> Vec<u8> {
    let radix_f = f64::from(radix);
    let mut digits = Vec::new();
    while exponent_field(integer / radix_f) > 1075 {
        integer /= radix_f;
        digits.push(0);
    }
    loop {
        let remainder = integer % radix_f;
        digits.push(remainder as u8);
        integer = (integer - remainder) / radix_f;
        if integer <= 0.0 {
            break;
        }
    }
    digits.reverse();
    digits
}

#[cfg(feature = "local-number-formatters")]
fn exponent_field(value: f64) -> u32 {
    ((value.to_bits() >> 52) & 0x7ff) as u32
}

fn digit_char(digit: u8) -> u8 {
    if digit < 10 {
        b'0' + digit
    } else {
        b'a' + (digit - 10)
    }
}

/// The shortest decimal digits of a positive finite number and their leading exponent.
#[cfg(feature = "local-number-formatters")]
fn shortest_digits(value: f64) -> (String, i32) {
    let mut buffer = ryu_js::Buffer::new();
    let text = buffer.format_finite(value);
    let (mantissa, explicit_exp) = match text.split_once('e') {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().unwrap_or(0)),
        None => (text, 0),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut combined = String::with_capacity(int_part.len() + frac_part.len());
    combined.push_str(int_part);
    combined.push_str(frac_part);
    let significant = combined.trim_start_matches('0');
    if significant.is_empty() {
        return ("0".to_owned(), 0);
    }
    let leading_zeros = combined.len() - significant.len();
    let digits = significant.trim_end_matches('0');
    let exponent = int_part.len() as i32 - leading_zeros as i32 - 1 + explicit_exp;
    (digits.to_owned(), exponent)
}

#[cfg(feature = "local-number-formatters")]
fn pow10(exponent: u32) -> BigUint {
    BigUint::from(10u8).pow(exponent)
}

#[inline]
pub(super) fn decode_positive(value: f64) -> (u64, i32) {
    let bits = value.to_bits();
    let exp_field = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    if exp_field == 0 {
        (frac, -1074)
    } else {
        (frac | (1u64 << 52), exp_field - 1075)
    }
}

#[cfg(feature = "local-number-formatters")]
fn decimal_exponent(num: &BigUint, den: &BigUint) -> i32 {
    let mut exponent = num.to_str_radix(10).len() as i32 - den.to_str_radix(10).len() as i32;
    let at_least = if exponent >= 0 {
        num >= &(den * pow10(exponent as u32))
    } else {
        &(num * pow10((-exponent) as u32)) >= den
    };
    if !at_least {
        exponent -= 1;
    }
    exponent
}

/// Returns exactly `precision` significant decimal digits and the leading exponent.
#[cfg(feature = "local-number-formatters")]
fn significant_digits(value: f64, precision: u32) -> (String, i32) {
    let (mantissa, e2) = decode_positive(value);
    let numerator = BigUint::from(mantissa);
    let (num, den) = if e2 >= 0 {
        (numerator << (e2 as u32), BigUint::from(1u8))
    } else {
        (numerator, BigUint::from(1u8) << ((-e2) as u32))
    };
    let mut exponent = decimal_exponent(&num, &den);
    let scale = precision as i32 - 1 - exponent;
    let (scaled_num, scaled_den) = if scale >= 0 {
        (num * pow10(scale as u32), den)
    } else {
        (num, den * pow10((-scale) as u32))
    };
    let mut quotient = &scaled_num / &scaled_den;
    let remainder = &scaled_num % &scaled_den;
    let round_up = (&remainder << 1u32) >= scaled_den;
    if round_up {
        quotient += 1u8;
    }
    let limit = pow10(precision);
    if quotient >= limit {
        quotient = &quotient / &BigUint::from(10u8);
        exponent += 1;
    }
    let mut digits = quotient.to_str_radix(10);
    if digits.len() < precision as usize {
        let zeros = "0".repeat(precision as usize - digits.len());
        digits.insert_str(0, &zeros);
    }
    (digits, exponent)
}

#[cfg(feature = "local-number-formatters")]
fn push_mantissa(out: &mut String, digits: &str) {
    out.push(char::from(digits.as_bytes()[0]));
    if digits.len() > 1 {
        out.push('.');
        out.push_str(&digits[1..]);
    }
}

#[cfg(feature = "local-number-formatters")]
fn push_exponent(out: &mut String, exponent: i32) {
    out.push('e');
    out.push(if exponent >= 0 { '+' } else { '-' });
    out.push_str(&exponent.unsigned_abs().to_string());
}

#[cfg(feature = "local-number-formatters")]
fn format_exponential(negative: bool, digits: &str, exponent: i32) -> String {
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    push_mantissa(&mut out, digits);
    push_exponent(&mut out, exponent);
    out
}

/// Formats `Number.prototype.toFixed(digits)`.
#[cfg(feature = "local-number-formatters")]
pub fn to_fixed(value: f64, digits: u32) -> Result<String, JsError> {
    if digits > MAX_DIGITS {
        return Err(range_error(
            "toFixed() digits argument must be between 0 and 100",
        ));
    }
    if !value.is_finite() || value.abs() >= 1e21 {
        return Ok(number_to_string(value, 10));
    }
    let (mantissa, exponent) = decode_positive(value.abs());
    let scaled = BigUint::from(mantissa) * pow10(digits);
    let shift = exponent.unsigned_abs();
    let rounded = if exponent < 0 {
        (scaled + (BigUint::from(1u8) << (shift - 1))) >> shift
    } else {
        scaled << shift
    };
    let places = digits as usize;
    let mut text = format!("{:0>1$}", rounded.to_str_radix(10), places + 1);
    if places > 0 {
        text.insert(text.len() - places, '.');
    }
    if value < 0.0 {
        text.insert(0, '-');
    }
    Ok(text)
}

/// Formats `Number.prototype.toExponential(fractionDigits)`.
#[cfg(feature = "local-number-formatters")]
pub fn to_exponential(value: f64, fraction_digits: Option<u32>) -> Result<String, JsError> {
    if !value.is_finite() {
        return Ok(number_to_string(value, 10));
    }
    if fraction_digits.is_some_and(|digits| digits > MAX_DIGITS) {
        return Err(range_error(
            "toExponential() argument must be between 0 and 100",
        ));
    }
    let negative = value < 0.0;
    let magnitude = value.abs();
    if magnitude == 0.0 {
        let zeros = fraction_digits.map_or(1, |digits| digits as usize + 1);
        return Ok(format_exponential(false, &"0".repeat(zeros), 0));
    }
    let (digits, exponent) = match fraction_digits {
        Some(digits) => significant_digits(magnitude, digits + 1),
        None => shortest_digits(magnitude),
    };
    Ok(format_exponential(negative, &digits, exponent))
}

/// Formats `Number.prototype.toPrecision(precision)`.
#[cfg(feature = "local-number-formatters")]
pub fn to_precision(value: f64, precision: u32) -> Result<String, JsError> {
    if !value.is_finite() {
        return Ok(number_to_string(value, 10));
    }
    if precision == 0 || precision > MAX_DIGITS {
        return Err(range_error(
            "precision must be an integer at least 1 and no greater than 100",
        ));
    }
    let negative = value < 0.0;
    let magnitude = value.abs();
    if magnitude == 0.0 {
        let digits = "0".repeat(precision as usize);
        return Ok(format_precision(false, &digits, 0, precision));
    }
    let (digits, exponent) = significant_digits(magnitude, precision);
    Ok(format_precision(negative, &digits, exponent, precision))
}

#[cfg(feature = "local-number-formatters")]
fn format_precision(negative: bool, digits: &str, exponent: i32, precision: u32) -> String {
    let p = precision as i32;
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if exponent < -6 || exponent >= p {
        push_mantissa(&mut out, digits);
        push_exponent(&mut out, exponent);
        return out;
    }
    let e_inc = exponent + 1;
    if e_inc == p {
        out.push_str(digits);
        return out;
    }
    if exponent >= 0 {
        let split = (exponent + 1) as usize;
        out.push_str(&digits[..split]);
        out.push('.');
        out.push_str(&digits[split..]);
    } else {
        out.push_str("0.");
        for _ in 0..(-e_inc) {
            out.push('0');
        }
        out.push_str(digits);
    }
    out
}

pub(super) fn digit_value(byte: u8, radix: u8) -> Option<u32> {
    let value = match byte {
        b'0'..=b'9' => u32::from(byte - b'0'),
        b'a'..=b'z' => u32::from(byte - b'a' + 10),
        b'A'..=b'Z' => u32::from(byte - b'A' + 10),
        _ => return None,
    };
    (value < u32::from(radix)).then_some(value)
}

pub(super) fn strip_sign(s: &str) -> (bool, &str) {
    match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    }
}

pub(super) fn strip_radix_prefix(s: &str) -> Option<(u8, &str)> {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'0' {
        return None;
    }
    let radix = match bytes[1] {
        b'x' | b'X' => 16,
        b'b' | b'B' => 2,
        b'o' | b'O' => 8,
        _ => return None,
    };
    Some((radix, &s[2..]))
}

/// True when `digits` is non-empty and every byte is a digit of `radix`.
pub(super) fn valid_bigint_digits(digits: &str, radix: u8) -> bool {
    !digits.is_empty()
        && digits
            .bytes()
            .all(|byte| digit_value(byte, radix).is_some())
}

/// Parses `digits` in `radix`, rejecting bytes that are not digits of that radix.
pub(super) fn parse_bigint_digits(
    digits: &str,
    radix: u8,
) -> Result<Option<BigInt>, BigIntOverflow> {
    if !valid_bigint_digits(digits, radix) {
        return Ok(None);
    }
    BigInt::try_parse_bytes(digits.as_bytes(), u32::from(radix))
}

/// Parses `digits` in `radix`, returning `None` on invalid or oversized input.
pub(super) fn parse_digits(digits: &str, radix: u8) -> Option<BigInt> {
    parse_bigint_digits(digits, radix).ok().flatten()
}

/// More significant digits than this can only be infinity in a Number.
fn radix_digit_limit(radix: u8) -> usize {
    math::ceil(1025.0 / math::log2(f64::from(radix))) as usize
}

fn parse_radix_digits(digits: &str, radix: u8) -> Option<f64> {
    if digits
        .bytes()
        .all(|byte| digit_value(byte, radix).is_some())
        && digits.trim_start_matches('0').len() > radix_digit_limit(radix)
    {
        return Some(f64::INFINITY);
    }
    parse_digits(digits, radix).map(|value| to_f64(&value))
}

/// Scans the decimal number at `start` and returns its end. With `strict`, an exponent marker
/// without digits fails the scan instead of ending the number before it.
fn scan_decimal(bytes: &[u8], start: usize, strict: bool) -> Option<usize> {
    let mut index = start;
    let mut digits = 0;
    while matches!(bytes.get(index), Some(b'0'..=b'9')) {
        index += 1;
        digits += 1;
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        while matches!(bytes.get(index), Some(b'0'..=b'9')) {
            index += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        let mut exponent_end = index + 1;
        if matches!(bytes.get(exponent_end), Some(b'+' | b'-')) {
            exponent_end += 1;
        }
        let exponent_start = exponent_end;
        while matches!(bytes.get(exponent_end), Some(b'0'..=b'9')) {
            exponent_end += 1;
        }
        if exponent_end > exponent_start {
            index = exponent_end;
        } else if strict {
            return None;
        }
    }
    Some(index)
}

fn is_valid_decimal(s: &str) -> bool {
    let bytes = s.as_bytes();
    let start = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    scan_decimal(bytes, start, true) == Some(bytes.len())
}

/// Implements `ToNumber` for a String value.
pub fn string_to_number(raw: &str) -> f64 {
    let s = raw.trim_matches(is_js_whitespace);
    if s.is_empty() {
        return 0.0;
    }
    if let Some((radix, digits)) = strip_radix_prefix(s) {
        return parse_radix_digits(digits, radix).unwrap_or(f64::NAN);
    }
    let (negative, rest) = strip_sign(s);
    if rest == "Infinity" {
        return if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if rest.is_empty() || !is_valid_decimal(s) {
        return f64::NAN;
    }
    s.parse::<f64>().unwrap_or(f64::NAN)
}

/// Implements `parseInt(string, radix)` with an already-converted `ToInt32` radix.
pub fn parse_int(raw: &str, radix: i32) -> f64 {
    let s = raw.trim_start_matches(is_js_whitespace);
    let (negative, mut digits) = strip_sign(s);
    if radix != 0 && !(2..=36).contains(&radix) {
        return f64::NAN;
    }
    let mut base = if radix == 0 { 10 } else { radix as u8 };
    let has_prefix = (radix == 0 || radix == 16)
        && digits
            .get(..2)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("0x"));
    if has_prefix {
        digits = &digits[2..];
        base = 16;
    }
    let end = digits
        .bytes()
        .take_while(|&byte| digit_value(byte, base).is_some())
        .count();
    if end == 0 {
        return f64::NAN;
    }
    let digits = &digits[..end];
    if digits.trim_start_matches('0').len() > radix_digit_limit(base) {
        return if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let magnitude = match u64::from_str_radix(digits, u32::from(base)) {
        Ok(small) => small as f64,
        Err(_) => parse_digits(digits, base).map_or(f64::NAN, |big| to_f64(&big)),
    };
    if magnitude == 0.0 {
        return if negative { -0.0 } else { 0.0 };
    }
    if negative { -magnitude } else { magnitude }
}

/// Implements `parseFloat(string)`.
pub fn parse_float(raw: &str) -> f64 {
    let s = raw.trim_start_matches(is_js_whitespace);
    if s.is_empty() {
        return f64::NAN;
    }
    let bytes = s.as_bytes();
    let (negative, start) = if bytes.first() == Some(&b'-') {
        (true, 1)
    } else if bytes.first() == Some(&b'+') {
        (false, 1)
    } else {
        (false, 0)
    };
    if s[start..].starts_with("Infinity") {
        return if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let Some(end) = scan_decimal(bytes, start, false) else {
        return f64::NAN;
    };
    s[..end].parse::<f64>().unwrap_or(f64::NAN)
}

/// Implements `ToInt32` over an already-converted Number.
#[inline]
pub fn to_int32(value: f64) -> i32 {
    // The cast saturates outside the range of `i64` and maps NaN to 0.
    match value as i64 {
        i64::MIN | i64::MAX => to_int32_large(value),
        int => int as i32,
    }
}

#[cold]
fn to_int32_large(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    // The magnitude is at least 2^63, so the value is the significand shifted left by 11 or more.
    let bits = value.to_bits();
    let shift = ((bits >> 52) & 0x7ff) as u32 - 1075;
    let low = (bits as u32).checked_shl(shift).unwrap_or(0) as i32;
    if value < 0.0 { low.wrapping_neg() } else { low }
}

/// Implements `ToUint32` over an already-converted Number.
pub fn to_uint32(value: f64) -> u32 {
    to_int32(value) as u32
}

/// Implements `ToIntegerOrInfinity` over an already-converted Number.
pub fn to_integer_or_infinity(value: f64) -> f64 {
    if value.is_nan() || value == 0.0 {
        return 0.0;
    }
    let truncated = math::trunc(value);
    if truncated == 0.0 { 0.0 } else { truncated }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    fn is_negative_zero(value: f64) -> bool {
        value == 0.0 && value.is_sign_negative()
    }

    #[test]
    fn unary_minus_of_i32_zero_yields_negative_zero() {
        let rows: &[(&str, &str)] = &[
            ("var x = 0; x = -x; 1 / x", "-Infinity"),
            ("var x = -0; x = -x; 1 / x", "Infinity"),
            ("var x = 5; x = -x; x", "-5"),
            ("var x = -2147483648; x = -x; x", "2147483648"),
            ("1 / (-(0))", "-Infinity"),
            ("var x = 1; x = -x; 1 / x", "-1"),
        ];
        for (source, expected) in rows {
            assert_eq!(
                crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}")),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn number_to_string_decimal_matches_ecma() {
        assert_eq!(number_to_string(f64::NAN, 10), "NaN");
        assert_eq!(number_to_string(f64::INFINITY, 10), "Infinity");
        assert_eq!(number_to_string(f64::NEG_INFINITY, 10), "-Infinity");
        assert_eq!(number_to_string(0.0, 10), "0");
        assert_eq!(number_to_string(-0.0, 10), "0");
        assert_eq!(number_to_string(0.1, 10), "0.1");
        assert_eq!(number_to_string(0.000001, 10), "0.000001");
        assert_eq!(number_to_string(0.0000001, 10), "1e-7");
        assert_eq!(
            number_to_string(1111111111111111111111.0, 10),
            "1.1111111111111111e+21"
        );
        assert_eq!(number_to_string(123456789.0, 10), "123456789");
    }

    #[cfg(feature = "local-number-formatters")]
    #[test]
    fn number_to_string_radix_matches_node() {
        assert_eq!(number_to_string(255.0, 16), "ff");
        assert_eq!(number_to_string(-255.0, 16), "-ff");
        assert_eq!(number_to_string(255.0, 2), "11111111");
        assert_eq!(number_to_string(90.12, 16), "5a.1eb851eb852");
        assert_eq!(number_to_string(0.1, 16), "0.1999999999999a");
        assert_eq!(number_to_string(0.01, 16), "0.028f5c28f5c28f6");
        assert_eq!(number_to_string(0.00001, 16), "0.0000a7c5ac471b4788");
        assert_eq!(
            number_to_string(111111111111111111111.0, 16),
            "605f9f6dd18bc8000"
        );
        assert_eq!(number_to_string(0.1600057092765239, 36), "0.5rd85dm1ixq");
        assert_eq!(number_to_string(-0.0, 16), "0");
        assert_eq!(number_to_string(f64::NAN, 16), "NaN");
        assert_eq!(number_to_string(f64::INFINITY, 16), "Infinity");
        assert_eq!(number_to_string(-f64::INFINITY, 16), "-Infinity");
        assert_eq!(number_to_string(0.5, 2), "0.1");
        assert_eq!(
            number_to_string(5e-324, 2),
            format!("0.{}1", "0".repeat(1073))
        );
    }

    #[cfg(feature = "local-number-formatters")]
    #[test]
    fn number_to_string_large_binary_matches_node() {
        let expected = format!(
            "100011100110011110011100001011110101111001000101{}",
            "0".repeat(1024 - 48)
        );
        assert_eq!(number_to_string(1e308, 2), expected);
    }

    #[cfg(feature = "local-number-formatters")]
    #[test]
    fn to_fixed_cases_and_range_errors() {
        assert_eq!(to_fixed(0.0, 0).unwrap(), "0");
        assert_eq!(to_fixed(2.949029909160572e-18, 9).unwrap(), "0.000000000");
        assert_eq!(
            to_fixed(-2.949029909160572e-18, 20).unwrap(),
            "-0.00000000000000000295"
        );
        assert_eq!(
            to_fixed(5e-324, 100).unwrap(),
            format!("0.{}", "0".repeat(100))
        );
        assert_eq!(
            to_fixed(999999999999999900000.0, 1).unwrap(),
            "999999999999999868928.0"
        );
        assert_eq!(to_fixed(-0.0, 2).unwrap(), "0.00");
        assert_eq!(to_fixed(1.35, 1).unwrap(), "1.4");
        assert_eq!(to_fixed(1.25, 1).unwrap(), "1.3");
        assert_eq!(to_fixed(0.5, 0).unwrap(), "1");
        assert_eq!(to_fixed(-0.5, 0).unwrap(), "-1");
        assert_eq!(
            to_fixed(0.123123123123123, 20).unwrap(),
            "0.12312312312312299889"
        );
        assert_eq!(
            to_fixed(1111111111111111111111.0, 8).unwrap(),
            "1.1111111111111111e+21"
        );
        assert_eq!(to_fixed(f64::NAN, 2).unwrap(), "NaN");
        assert_eq!(to_fixed(f64::INFINITY, 2).unwrap(), "Infinity");
        assert_eq!(to_fixed(f64::NEG_INFINITY, 2).unwrap(), "-Infinity");
        assert_eq!(to_fixed(1.0, 100).unwrap().len(), 102);
        assert_eq!(to_fixed(1.0, 101).unwrap_err().kind, ErrorKind::RangeError);
        assert_eq!(
            to_fixed(f64::NAN, 101).unwrap_err().kind,
            ErrorKind::RangeError
        );
    }

    #[cfg(feature = "local-number-formatters")]
    #[test]
    fn to_exponential_default_and_fixed_digits() {
        assert_eq!(to_exponential(0.0, None).unwrap(), "0e+0");
        assert_eq!(to_exponential(-0.0, None).unwrap(), "0e+0");
        assert_eq!(to_exponential(5.0, None).unwrap(), "5e+0");
        assert_eq!(to_exponential(1234.0, None).unwrap(), "1.234e+3");
        assert_eq!(to_exponential(1000.0, None).unwrap(), "1e+3");
        assert_eq!(to_exponential(120.0, None).unwrap(), "1.2e+2");
        assert_eq!(to_exponential(0.0001, None).unwrap(), "1e-4");
        assert_eq!(to_exponential(1.5, Some(0)).unwrap(), "2e+0");
        assert_eq!(to_exponential(1.234, Some(2)).unwrap(), "1.23e+0");
        assert_eq!(to_exponential(99.95, Some(2)).unwrap(), "1.00e+2");
        assert_eq!(to_exponential(9.95, Some(0)).unwrap(), "1e+1");
        assert_eq!(to_exponential(-1.35, Some(1)).unwrap(), "-1.4e+0");
        assert_eq!(to_exponential(0.0, Some(2)).unwrap(), "0.00e+0");
        assert_eq!(to_exponential(1e-7, None).unwrap(), "1e-7");
        assert_eq!(to_exponential(1e-7, Some(2)).unwrap(), "1.00e-7");
        assert_eq!(to_exponential(f64::NAN, Some(101)).unwrap(), "NaN");
        assert_eq!(
            to_exponential(f64::INFINITY, Some(101)).unwrap(),
            "Infinity"
        );
        assert_eq!(
            to_exponential(1.0, Some(101)).unwrap_err().kind,
            ErrorKind::RangeError
        );
    }

    #[cfg(feature = "local-number-formatters")]
    #[test]
    fn to_precision_cases_and_range_errors() {
        assert_eq!(to_precision(123456789.0, 1).unwrap(), "1e+8");
        assert_eq!(to_precision(123456789.0, 4).unwrap(), "1.235e+8");
        assert_eq!(to_precision(123456789.0, 9).unwrap(), "123456789");
        assert_eq!(to_precision(-123456789.0, 4).unwrap(), "-1.235e+8");
        assert_eq!(to_precision(0.1, 4).unwrap(), "0.1000");
        assert_eq!(to_precision(0.0, 1).unwrap(), "0");
        assert_eq!(to_precision(-0.0, 5).unwrap(), "0.0000");
        assert_eq!(to_precision(9.95, 2).unwrap(), "9.9");
        assert_eq!(to_precision(99.95, 3).unwrap(), "100");
        assert_eq!(to_precision(999.95, 4).unwrap(), "1000");
        assert_eq!(to_precision(0.00456, 3).unwrap(), "0.00456");
        assert_eq!(to_precision(0.0000001, 2).unwrap(), "1.0e-7");
        assert_eq!(to_precision(1.0 / 3.0, 17).unwrap(), "0.33333333333333331");
        assert_eq!(
            to_precision(1.0 / 3.0, 60).unwrap(),
            "0.333333333333333314829616256247390992939472198486328125000000"
        );
        assert_eq!(
            to_precision(123456789.0, 50).unwrap(),
            "123456789.00000000000000000000000000000000000000000"
        );
        assert_eq!(to_precision(123.0, 4).unwrap(), "123.0");
        assert_eq!(to_precision(0.1 + 0.2, 1).unwrap(), "0.3");
        assert_eq!(to_precision(1.0, 100).unwrap().len(), 101);
        assert_eq!(to_precision(f64::NAN, 0).unwrap(), "NaN");
        assert_eq!(to_precision(f64::INFINITY, 101).unwrap(), "Infinity");
        assert_eq!(
            to_precision(1.0, 0).unwrap_err().kind,
            ErrorKind::RangeError
        );
        assert_eq!(
            to_precision(1.0, 101).unwrap_err().kind,
            ErrorKind::RangeError
        );
    }

    #[test]
    fn string_to_number_handles_trimming_and_radix_prefixes() {
        assert_eq!(string_to_number(""), 0.0);
        assert_eq!(string_to_number("   \t\n"), 0.0);
        assert_eq!(string_to_number("\u{FEFF} 1 \u{FEFF}"), 1.0);
        assert_eq!(string_to_number("0x10"), 16.0);
        assert_eq!(string_to_number("0b101"), 5.0);
        assert_eq!(string_to_number("0o17"), 15.0);
        assert_eq!(string_to_number("0Xff"), 255.0);
        assert_eq!(string_to_number("1e5"), 100000.0);
        assert_eq!(string_to_number(".5"), 0.5);
        assert_eq!(string_to_number("5."), 5.0);
        assert_eq!(string_to_number("+Infinity"), f64::INFINITY);
        assert_eq!(string_to_number("-Infinity"), f64::NEG_INFINITY);
        assert_eq!(string_to_number("1e400"), f64::INFINITY);
        assert_eq!(string_to_number("1e-400"), 0.0);
        assert!(is_negative_zero(string_to_number("-0")));
        assert!(string_to_number("-0x0").is_nan());
        assert!(is_negative_zero(string_to_number("-0.0")));
        assert!(string_to_number("infinity").is_nan());
        assert!(string_to_number("NaN").is_nan());
        assert!(string_to_number("-0x1").is_nan());
        assert!(string_to_number("0x").is_nan());
        assert!(string_to_number("0x1g").is_nan());
        assert!(string_to_number("123abc").is_nan());
        assert!(string_to_number("1e").is_nan());
        assert!(string_to_number(".").is_nan());
        assert!(string_to_number("\u{0085}1").is_nan());
    }

    #[test]
    fn parse_int_matches_ecma() {
        assert_eq!(parse_int("6", 0), 6.0);
        assert_eq!(parse_int("-9", 0), -9.0);
        assert_eq!(parse_int("0xA", 0), 10.0);
        assert_eq!(parse_int("0xA", 16), 10.0);
        assert_eq!(parse_int("0xA", 10), 0.0);
        assert_eq!(parse_int("018", 0), 18.0);
        assert_eq!(parse_int("  +1000", 0), 1000.0);
        assert!(parse_int("hello", 0).is_nan());
        assert!(parse_int("", 0).is_nan());
        assert!(parse_int("10", 1).is_nan());
        assert!(parse_int("10", 37).is_nan());
        assert!(is_negative_zero(parse_int("-0", 0)));
        assert_eq!(parse_int("1000", 2), 8.0);
        assert_eq!(parse_int("-1000", 36), -46656.0);
        assert_eq!(
            parse_int("99999999999999999999", 10),
            100000000000000000000.0
        );
        assert_eq!(
            parse_int("18446744073709551615", 10),
            18446744073709551616.0
        );
        assert_eq!(parse_int("9007199254740993", 10), 9007199254740992.0);
        assert_eq!(parse_int("1000", 16), 4096.0);
        assert!(is_negative_zero(parse_int("-000", 0)));
        assert_eq!(parse_int("-0x10", 0), -16.0);
        assert_eq!(parse_int("zz", 36), 1295.0);
    }

    #[test]
    fn parse_float_prefixes_and_rejects_garbage() {
        assert_eq!(parse_float("6.5"), 6.5);
        assert_eq!(parse_float("  -99.7zz"), -99.7);
        assert_eq!(parse_float("12.34.56"), 12.34);
        assert_eq!(parse_float("0x10"), 0.0);
        assert_eq!(parse_float("1e"), 1.0);
        assert_eq!(parse_float("1e+"), 1.0);
        assert_eq!(parse_float(".5e2zz"), 50.0);
        assert_eq!(parse_float("Infinity!"), f64::INFINITY);
        assert_eq!(parse_float("-Infinity"), f64::NEG_INFINITY);
        assert_eq!(parse_float("+Infinity"), f64::INFINITY);
        assert!(parse_float("infinity").is_nan());
        assert!(parse_float("NaN").is_nan());
        assert!(parse_float("").is_nan());
        assert!(parse_float("  ").is_nan());
        assert!(parse_float(".").is_nan());
        assert!(is_negative_zero(parse_float("-0")));
        assert!(is_negative_zero(parse_float("-0.00x")));
        assert_eq!(parse_float("\u{FEFF}2.5"), 2.5);
    }

    #[test]
    fn integer_and_number_coercions_match_ecma() {
        assert_eq!(to_int32(0.0), 0);
        assert_eq!(to_int32(-0.0), 0);
        assert_eq!(to_int32(f64::NAN), 0);
        assert_eq!(to_int32(f64::INFINITY), 0);
        assert_eq!(to_int32(f64::NEG_INFINITY), 0);
        assert_eq!(to_int32(4294967296.0), 0);
        assert_eq!(to_int32(4294967297.0), 1);
        assert_eq!(to_int32(-1.0), -1);
        assert_eq!(to_int32(-2147483648.0), i32::MIN);
        assert_eq!(to_int32(2147483648.0), i32::MIN);
        assert_eq!(to_int32(2147483649.0), i32::MIN + 1);
        assert_eq!(to_int32(9007199254740992.0), 0);
        assert_eq!(to_int32(-9007199254740994.0), -2);
        assert_eq!(to_int32(9223372036854777856.0), 2048);
        assert_eq!(to_int32(-9223372036854777856.0), -2048);
        assert_eq!(to_int32(-9223372036854775808.0), 0);
        assert_eq!(to_int32(4835703278458518845259776.0), i32::MIN);
        assert_eq!(to_int32(1e300), 0);
        assert_eq!(to_int32(-1.9), -1);
        assert_eq!(to_int32(1.9), 1);
        assert_eq!(to_uint32(-1.0), u32::MAX);
        assert_eq!(to_uint32(-2147483648.0), 0x8000_0000);
        assert_eq!(to_integer_or_infinity(f64::NAN), 0.0);
        assert_eq!(to_integer_or_infinity(-0.0), 0.0);
        assert!(to_integer_or_infinity(-0.0).is_sign_positive());
        assert_eq!(to_integer_or_infinity(f64::INFINITY), f64::INFINITY);
        assert_eq!(to_integer_or_infinity(f64::NEG_INFINITY), f64::NEG_INFINITY);
        assert_eq!(to_integer_or_infinity(-1.9), -1.0);
        assert_eq!(to_integer_or_infinity(2.9), 2.0);
        assert!(to_integer_or_infinity(-0.5).is_sign_positive());
        assert_eq!(to_integer_or_infinity(1e300), 1e300);
    }

    #[test]
    fn radix_parsing_stops_after_infinite_digit_counts() {
        let huge_hex = format!("0x{}", "f".repeat(1000));
        assert_eq!(string_to_number(&huge_hex), f64::INFINITY);
        let huge_binary = format!("0b{}", "1".repeat(2000));
        assert_eq!(string_to_number(&huge_binary), f64::INFINITY);
        let invalid_hex = format!("0x{}g", "f".repeat(1000));
        assert!(string_to_number(&invalid_hex).is_nan());
        let leading = format!("0x{}1", "0".repeat(5000));
        assert_eq!(string_to_number(&leading), 1.0);
        let all_zeros = format!("0x{}", "0".repeat(5000));
        assert_eq!(string_to_number(&all_zeros), 0.0);
        let decimal = format!("1{}", "0".repeat(308));
        assert_eq!(parse_int(&decimal, 10), 1e308);
        assert_eq!(parse_int(&format!("{decimal}1"), 10), f64::INFINITY);
        assert_eq!(
            parse_int(&format!("1{}", "0".repeat(309)), 10),
            f64::INFINITY
        );
        assert_eq!(
            parse_int(&format!("0x{}g", "f".repeat(1000)), 16),
            f64::INFINITY
        );
        assert_eq!(parse_int(&format!("{}1", "0".repeat(5000)), 10), 1.0);
        assert_eq!(parse_int("zzzzzzzzzz", 36), 3_656_158_440_062_975.0);
        assert_eq!(parse_int("1000", 2), 8.0);
    }
}
