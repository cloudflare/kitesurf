// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure ES2025 `Math.*` kernels with ECMA-262 special-case handling.

use core::f64::consts::{FRAC_PI_2, FRAC_PI_4, LN_2, PI};
use num_bigint::{BigInt, BigUint, Sign};

const MAX_SAFE_INTEGER_PLUS_ONE: f64 = 9_007_199_254_740_992.0;

pub fn abs(x: f64) -> f64 {
    x.abs()
}

pub fn acos(x: f64) -> f64 {
    x.acos()
}

pub fn acosh(x: f64) -> f64 {
    if x.is_nan() || x == f64::INFINITY {
        return x;
    }
    if x == 1.0 {
        return 0.0;
    }
    if x < 1.0 {
        return f64::NAN;
    }
    if x > 67_108_864.0 {
        return log(x) + LN_2;
    }
    x.acosh()
}

pub fn asin(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return x;
    }
    if !(-1.0..=1.0).contains(&x) {
        return f64::NAN;
    }
    x.asin()
}

pub fn asinh(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x.is_infinite() {
        return x;
    }
    let magnitude = x.abs();
    if magnitude > 67_108_864.0 {
        let inv = x.recip();
        return x.signum() * (magnitude.ln() + LN_2 + 0.25 * inv * inv);
    }
    x.asinh()
}

pub fn atan(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return x;
    }
    x.atan()
}

pub fn atanh(x: f64) -> f64 {
    const V8_NAN: f64 = f64::from_bits(0x7ff4_0000_0000_0000);
    const TINY: f64 = f64::from_bits(0x3e30_0000_0000_0000);
    if x.is_nan() || !(-1.0..=1.0).contains(&x) {
        return V8_NAN;
    }
    if x == 1.0 {
        return f64::INFINITY;
    }
    if x == -1.0 {
        return f64::NEG_INFINITY;
    }
    if x == 0.0 {
        return x;
    }
    let ax = x.abs();
    let result = if ax < 0.5 {
        if ax < TINY {
            return x;
        }
        let t = ax + ax;
        0.5 * log1p(t + t * ax / (1.0 - ax))
    } else {
        0.5 * log1p((ax + ax) / (1.0 - ax))
    };
    if x < 0.0 { -result } else { result }
}

pub fn atan2(y: f64, x: f64) -> f64 {
    if y.is_nan() || x.is_nan() {
        return f64::NAN;
    }
    if y.is_infinite() {
        if x.is_infinite() {
            let angle = if x.is_sign_negative() {
                3.0 * FRAC_PI_4
            } else {
                FRAC_PI_4
            };
            return if y.is_sign_negative() { -angle } else { angle };
        }
        return if y.is_sign_negative() {
            -FRAC_PI_2
        } else {
            FRAC_PI_2
        };
    }
    if y == 0.0 {
        let base = if x.is_sign_negative() { PI } else { 0.0 };
        return if y.is_sign_negative() { -base } else { base };
    }
    if x.is_infinite() {
        let positive_x = x.is_sign_positive();
        return match (y > 0.0, positive_x) {
            (true, true) => 0.0,
            (true, false) => PI,
            (false, true) => -0.0,
            (false, false) => -PI,
        };
    }
    if x == 0.0 {
        return if y > 0.0 { FRAC_PI_2 } else { -FRAC_PI_2 };
    }
    y.atan2(x)
}

pub fn cbrt(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x.is_infinite() {
        return x;
    }
    x.cbrt()
}

pub fn ceil(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x.is_infinite() {
        return x;
    }
    x.ceil()
}

pub fn clz32(x: u32) -> u32 {
    x.leading_zeros()
}

pub fn cos(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() {
        return f64::NAN;
    }
    if x == 0.0 {
        return 1.0;
    }
    x.cos()
}

pub fn cosh(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    if x == 0.0 {
        return 1.0;
    }
    x.cosh()
}

pub fn exp(x: f64) -> f64 {
    if x.is_nan() || x == f64::INFINITY {
        return x;
    }
    if x == 0.0 {
        return 1.0;
    }
    if x == f64::NEG_INFINITY {
        return 0.0;
    }
    x.exp()
}

pub fn expm1(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x == f64::INFINITY {
        return x;
    }
    if x == f64::NEG_INFINITY {
        return -1.0;
    }
    x.exp_m1()
}

pub fn floor(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x.is_infinite() {
        return x;
    }
    x.floor()
}

pub fn fround(x: f64) -> f64 {
    f64::from(x as f32)
}

/// Rounds to IEEE 754 binary16 precision and returns the binary64 value.
pub fn f16round(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x.is_infinite() {
        return x;
    }
    let bits = x.to_bits();
    let sign_mask = bits & (1u64 << 63);
    let exp_field = ((bits >> 52) & 0x7ff) as i32;
    if exp_field == 0 {
        return f64::from_bits(sign_mask);
    }
    let frac = bits & ((1u64 << 52) - 1);
    let significand = frac | (1u64 << 52);
    let mut exponent = exp_field - 1023;
    if exponent < -14 {
        return round_f16_subnormal(sign_mask, significand, exponent);
    }
    if exponent > 15 {
        return signed_infinity(sign_mask != 0);
    }
    let shift = 42u32;
    let mut mantissa = significand >> shift;
    let remainder = significand & ((1u64 << shift) - 1);
    let half = 1u64 << (shift - 1);
    if remainder > half || (remainder == half && (mantissa & 1) == 1) {
        mantissa += 1;
    }
    if mantissa >= 2048 {
        mantissa >>= 1;
        exponent += 1;
    }
    if exponent > 15 {
        return signed_infinity(sign_mask != 0);
    }
    let field = (exponent + 1023) as u64;
    let fraction = (mantissa & 0x3ff) << 42;
    f64::from_bits(sign_mask | (field << 52) | fraction)
}

fn round_f16_subnormal(sign_mask: u64, significand: u64, exponent: i32) -> f64 {
    let shift = 28 - exponent;
    let rounded = if shift >= 64 {
        0
    } else {
        round_shift_half_even(significand, shift as u32)
    };
    if rounded == 0 {
        return f64::from_bits(sign_mask);
    }
    if rounded >= 1024 {
        return f64::from_bits(sign_mask | (1u64 << 52));
    }
    let value = rounded as f64 * f64::from_bits(0x3e70_0000_0000_0000);
    f64::from_bits(sign_mask | value.to_bits())
}

fn round_shift_half_even(value: u64, shift: u32) -> u64 {
    let quotient = value >> shift;
    let remainder = value & ((1u64 << shift) - 1);
    let half = 1u64 << (shift - 1);
    if remainder > half || (remainder == half && (quotient & 1) == 1) {
        quotient + 1
    } else {
        quotient
    }
}

fn signed_infinity(negative: bool) -> f64 {
    if negative {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    }
}

pub fn hypot(values: &[f64]) -> f64 {
    if values.iter().any(|value| value.is_infinite()) {
        return f64::INFINITY;
    }
    if values.iter().any(|value| value.is_nan()) {
        return f64::NAN;
    }
    let mut max = 0.0_f64;
    for &value in values {
        let magnitude = value.abs();
        if magnitude > max {
            max = magnitude;
        }
    }
    if max == 0.0 {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    let mut compensation = 0.0;
    for &value in values {
        let scaled = value / max;
        let term = scaled * scaled - compensation;
        let next = sum + term;
        compensation = (next - sum) - term;
        sum = next;
    }
    max * sum.sqrt()
}

pub fn imul(a: i32, b: i32) -> i32 {
    a.wrapping_mul(b)
}

pub fn log(x: f64) -> f64 {
    if x.is_nan() || x == f64::INFINITY {
        return x;
    }
    if x == 1.0 {
        return 0.0;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x < 0.0 {
        return f64::NAN;
    }
    x.ln()
}

pub fn log1p(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x == f64::INFINITY {
        return x;
    }
    if x == -1.0 {
        return f64::NEG_INFINITY;
    }
    if x < -1.0 {
        return f64::NAN;
    }
    x.ln_1p()
}

pub fn log10(x: f64) -> f64 {
    if x.is_nan() || x == f64::INFINITY {
        return x;
    }
    if x == 1.0 {
        return 0.0;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x < 0.0 {
        return f64::NAN;
    }
    x.log10()
}

pub fn log2(x: f64) -> f64 {
    if x.is_nan() || x == f64::INFINITY {
        return x;
    }
    if x == 1.0 {
        return 0.0;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x < 0.0 {
        return f64::NAN;
    }
    x.log2()
}

pub fn max(values: &[f64]) -> f64 {
    let mut highest = f64::NEG_INFINITY;
    for &value in values {
        highest = max_pair(highest, value);
    }
    highest
}

pub fn min(values: &[f64]) -> f64 {
    let mut lowest = f64::INFINITY;
    for &value in values {
        lowest = min_pair(lowest, value);
    }
    lowest
}

fn max_pair(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a > b {
        a
    } else if b > a {
        b
    } else if a == 0.0 && b == 0.0 && a.is_sign_negative() && !b.is_sign_negative() {
        0.0
    } else {
        a
    }
}

fn min_pair(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a < b {
        a
    } else if b < a {
        b
    } else if a == 0.0 && b == 0.0 && (a.is_sign_negative() || b.is_sign_negative()) {
        -0.0
    } else {
        a
    }
}

fn is_integer(x: f64) -> bool {
    x.is_finite() && x.fract() == 0.0
}

fn is_odd_integer(x: f64) -> bool {
    if !is_integer(x) || x.abs() >= MAX_SAFE_INTEGER_PLUS_ONE {
        return false;
    }
    ((x as i64) & 1) != 0
}

pub fn pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() {
        return f64::NAN;
    }
    if exponent == 0.0 {
        return 1.0;
    }
    if base.is_nan() {
        return f64::NAN;
    }
    if exponent.is_infinite() {
        let magnitude = base.abs();
        if magnitude > 1.0 {
            return if exponent.is_sign_positive() {
                f64::INFINITY
            } else {
                0.0
            };
        }
        if magnitude == 1.0 {
            return f64::NAN;
        }
        return if exponent.is_sign_positive() {
            0.0
        } else {
            f64::INFINITY
        };
    }
    if base.is_infinite() {
        let odd = is_odd_integer(exponent);
        let negative = base.is_sign_negative();
        if exponent > 0.0 {
            return if negative && odd {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
        return if negative && odd { -0.0 } else { 0.0 };
    }
    if base == 0.0 {
        let odd = is_odd_integer(exponent);
        let negative = base.is_sign_negative();
        if exponent > 0.0 {
            return if negative && odd { -0.0 } else { 0.0 };
        }
        return if negative && odd {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if base < 0.0 && !is_integer(exponent) {
        return f64::NAN;
    }
    base.powf(exponent)
}

pub fn round(x: f64) -> f64 {
    if !x.is_finite() || x.fract() == 0.0 {
        return x;
    }
    if x > 0.0 && x < 0.5 {
        return 0.0;
    }
    if (-0.5..0.0).contains(&x) {
        return -0.0;
    }
    let truncated = x.trunc();
    let fraction = x - truncated;
    if fraction >= 0.5 {
        truncated + 1.0
    } else if fraction < -0.5 {
        truncated - 1.0
    } else {
        truncated
    }
}

pub fn sign(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return x;
    }
    if x < 0.0 { -1.0 } else { 1.0 }
}

pub fn sin(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return x;
    }
    if x.is_infinite() {
        return f64::NAN;
    }
    x.sin()
}

pub fn sinh(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x.is_infinite() {
        return x;
    }
    x.sinh()
}

pub fn sqrt(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x == f64::INFINITY {
        return x;
    }
    if x < 0.0 {
        return f64::NAN;
    }
    x.sqrt()
}

pub fn tan(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return x;
    }
    if x.is_infinite() {
        return f64::NAN;
    }
    x.tan()
}

pub fn tanh(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return x;
    }
    if x.is_infinite() {
        return if x.is_sign_negative() { -1.0 } else { 1.0 };
    }
    x.tanh()
}

pub fn trunc(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x.is_infinite() {
        return x;
    }
    x.trunc()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SumState {
    MinusZero,
    Finite,
    PlusInfinity,
    MinusInfinity,
    NotANumber,
}

/// Implements `Math.sumPrecise` over an already-validated Number list.
pub fn sum_precise(values: &[f64]) -> f64 {
    let mut state = SumState::MinusZero;
    let mut total = BigInt::ZERO;
    for &value in values {
        state = accumulate_state(state, value);
        if state == SumState::Finite && value != 0.0 && !value.is_nan() && !value.is_infinite() {
            add_exact(&mut total, value);
        }
    }
    match state {
        SumState::NotANumber => f64::NAN,
        SumState::PlusInfinity => f64::INFINITY,
        SumState::MinusInfinity => f64::NEG_INFINITY,
        SumState::MinusZero => -0.0,
        SumState::Finite => dyadic_to_f64(&total),
    }
}

fn accumulate_state(state: SumState, value: f64) -> SumState {
    if state == SumState::NotANumber {
        return state;
    }
    if value.is_nan() {
        return SumState::NotANumber;
    }
    if value == f64::INFINITY {
        return if state == SumState::MinusInfinity {
            SumState::NotANumber
        } else {
            SumState::PlusInfinity
        };
    }
    if value == f64::NEG_INFINITY {
        return if state == SumState::PlusInfinity {
            SumState::NotANumber
        } else {
            SumState::MinusInfinity
        };
    }
    if matches!(state, SumState::PlusInfinity | SumState::MinusInfinity) {
        return state;
    }
    if value == 0.0 && value.is_sign_negative() {
        return state;
    }
    SumState::Finite
}

fn add_exact(total: &mut BigInt, value: f64) {
    let bits = value.to_bits();
    let negative = (bits >> 63) != 0;
    let exp_field = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    let (mantissa, e2) = if exp_field == 0 {
        (frac, -1074)
    } else {
        (frac | (1u64 << 52), exp_field - 1075)
    };
    let shift = (e2 + 1074) as u32;
    let term = BigInt::from(mantissa) << shift;
    if negative {
        *total -= term;
    } else {
        *total += term;
    }
}

fn dyadic_to_f64(total: &BigInt) -> f64 {
    if total.sign() == Sign::NoSign {
        return 0.0;
    }
    let negative = total.sign() == Sign::Minus;
    let magnitude = total.magnitude();
    let sign_mask = if negative { 1u64 << 63 } else { 0 };
    let bits = magnitude.bits();
    let magnitude_u64 = magnitude.to_u64_digits().first().copied().unwrap_or(0);
    if bits <= 52 {
        return f64::from_bits(sign_mask | magnitude_u64);
    }
    if bits == 53 {
        let fraction = magnitude_u64 & ((1u64 << 52) - 1);
        return f64::from_bits(sign_mask | (1u64 << 52) | fraction);
    }
    let shift = bits - 53;
    let shifted = magnitude >> shift;
    let mut quotient = shifted.to_u64_digits().first().copied().unwrap_or(0);
    let remainder = magnitude - (&shifted << shift);
    let half = BigUint::from(1u8) << (shift - 1);
    if remainder > half || (remainder == half && (quotient & 1) == 1) {
        quotient += 1;
    }
    let mut exponent = shift as i64 - 1074;
    if quotient == (1u64 << 53) {
        quotient >>= 1;
        exponent += 1;
    }
    let subject_exponent = exponent + 52;
    if subject_exponent > 1023 {
        return signed_infinity(negative);
    }
    let field = (subject_exponent + 1023) as u64;
    let fraction = quotient & ((1u64 << 52) - 1);
    f64::from_bits(sign_mask | (field << 52) | fraction)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same_bits(a: f64, b: f64) -> bool {
        a.to_bits() == b.to_bits()
    }

    #[test]
    fn unary_special_values_match_ecma() {
        assert!(abs(-0.0).is_sign_positive());
        assert_eq!(abs(f64::NEG_INFINITY), f64::INFINITY);
        assert_eq!(acos(1.0), 0.0);
        assert!(acos(2.0).is_nan());
        assert_eq!(acosh(1.0), 0.0);
        assert!(acosh(0.5).is_nan());
        assert_eq!(acosh(f64::INFINITY), f64::INFINITY);
        assert!(same_bits(asin(-0.0), -0.0));
        assert!(asin(1.5).is_nan());
        assert!(same_bits(asinh(-0.0), -0.0));
        assert_eq!(asinh(f64::NEG_INFINITY), f64::NEG_INFINITY);
        assert!(same_bits(atan(-0.0), -0.0));
        assert_eq!(atan(f64::INFINITY), FRAC_PI_2);
        assert!(same_bits(atanh(-0.0), -0.0));
        assert_eq!(atanh(1.0), f64::INFINITY);
        assert_eq!(atanh(-1.0), f64::NEG_INFINITY);
        assert!(atanh(2.0).is_nan());
        assert_eq!(cbrt(-8.0), -2.0);
        assert!(same_bits(cbrt(-0.0), -0.0));
        assert!(same_bits(ceil(-0.5), -0.0));
        assert_eq!(ceil(0.5), 1.0);
        assert_eq!(clz32(0), 32);
        assert_eq!(clz32(1), 31);
        assert_eq!(clz32(0xffff_ffff), 0);
        assert_eq!(cos(0.0), 1.0);
        assert!(cos(f64::INFINITY).is_nan());
        assert_eq!(cosh(-f64::INFINITY), f64::INFINITY);
        assert_eq!(cosh(0.0), 1.0);
        assert_eq!(exp(0.0), 1.0);
        assert_eq!(exp(f64::NEG_INFINITY), 0.0);
        assert_eq!(expm1(-f64::INFINITY), -1.0);
        assert!(same_bits(expm1(-0.0), -0.0));
        assert_eq!(floor(-0.5), -1.0);
        assert_eq!(floor(0.5), 0.0);
        assert_eq!(floor(f64::INFINITY), f64::INFINITY);
        assert_eq!(log(1.0), 0.0);
        assert_eq!(log(0.0), f64::NEG_INFINITY);
        assert!(log(-1.0).is_nan());
        assert_eq!(log1p(-1.0), f64::NEG_INFINITY);
        assert!(log1p(-2.0).is_nan());
        assert_eq!(log10(100.0), 2.0);
        assert_eq!(log2(8.0), 3.0);
        assert_eq!(log2(0.0), f64::NEG_INFINITY);
        assert!(same_bits(sign(-0.0), -0.0));
        assert!(same_bits(sign(-5.0), -1.0));
        assert_eq!(sign(5.0), 1.0);
        assert!(sign(f64::NAN).is_nan());
        assert!(same_bits(sin(-0.0), -0.0));
        assert!(sin(f64::INFINITY).is_nan());
        assert_eq!(sinh(f64::INFINITY), f64::INFINITY);
        assert!(same_bits(sqrt(-0.0), -0.0));
        assert!(sqrt(-1.0).is_nan());
        assert_eq!(sqrt(f64::INFINITY), f64::INFINITY);
        assert!(same_bits(tan(-0.0), -0.0));
        assert!(tan(f64::INFINITY).is_nan());
        assert_eq!(tanh(f64::INFINITY), 1.0);
        assert_eq!(tanh(f64::NEG_INFINITY), -1.0);
        assert!(same_bits(trunc(-0.5), -0.0));
        assert_eq!(trunc(1.9), 1.0);
    }

    #[test]
    fn atan2_quadrants_and_signed_zeros() {
        assert_eq!(atan2(0.0, 0.0), 0.0);
        assert!(same_bits(atan2(-0.0, 0.0), -0.0));
        assert_eq!(atan2(0.0, -0.0), PI);
        assert_eq!(atan2(-0.0, -0.0), -PI);
        assert_eq!(atan2(f64::INFINITY, f64::INFINITY), FRAC_PI_4);
        assert_eq!(atan2(f64::INFINITY, f64::NEG_INFINITY), 3.0 * FRAC_PI_4);
        assert_eq!(atan2(f64::NEG_INFINITY, f64::INFINITY), -FRAC_PI_4);
        assert_eq!(
            atan2(f64::NEG_INFINITY, f64::NEG_INFINITY),
            -3.0 * FRAC_PI_4
        );
        assert_eq!(atan2(1.0, f64::INFINITY), 0.0);
        assert!(same_bits(atan2(-1.0, f64::INFINITY), -0.0));
        assert_eq!(atan2(1.0, f64::NEG_INFINITY), PI);
        assert_eq!(atan2(-1.0, f64::NEG_INFINITY), -PI);
        assert_eq!(atan2(1.0, 0.0), FRAC_PI_2);
        assert_eq!(atan2(-1.0, -0.0), -FRAC_PI_2);
        assert!(atan2(f64::NAN, 1.0).is_nan());
    }

    #[test]
    fn atanh_and_asinh_match_chrome_values() {
        let atanh_rows = [
            (0.00001, 0.000010000000000333335),
            (0.5, 0.5493061443340549),
            (-0.3, -0.30951960420311175),
            (0.9999999999999999, 18.714973875118524),
            (-0.25, -0.2554128118829953),
        ];
        for (x, expected) in atanh_rows {
            assert!(
                (atanh(x) - expected).abs() <= expected.abs() * 2.3e-16,
                "{x}"
            );
        }
        assert!(same_bits(atanh(1e-300), 1e-300));
        let asinh_rows = [
            (0.5, 0.48121182505960347),
            (1.5, 1.1947632172871094),
            (-3.0, -1.8184464592320668),
            (10_000_000.0, 16.811242831518268),
            (1e-30, 1e-30),
        ];
        for (x, expected) in asinh_rows {
            assert!(
                (asinh(x) - expected).abs() <= expected.abs() * 2.3e-16,
                "{x}"
            );
        }
        assert_eq!(atanh(2.0).to_bits(), 0x7ff4000000000000);
        assert_eq!(atanh(f64::NAN).to_bits(), 0x7ff4000000000000);
        assert!(same_bits(asinh(f64::NAN), f64::NAN));
    }

    #[test]
    fn rounding_and_float_narrowing() {
        assert_eq!(round(0.5), 1.0);
        assert_eq!(round(-0.5), -0.0);
        assert!(same_bits(round(-0.5), -0.0));
        assert_eq!(round(1.5), 2.0);
        assert_eq!(round(2.5), 3.0);
        assert_eq!(round(-1.5), -1.0);
        assert_eq!(round(-2.5), -2.0);
        assert_eq!(round(-1.6), -2.0);
        assert_eq!(round(0.49999999999999994), 0.0);
        assert!(same_bits(round(-0.0), -0.0));
        assert_eq!(round(f64::INFINITY), f64::INFINITY);
        assert_eq!(fround(1.1), f64::from(1.1f32));
        assert!(same_bits(fround(-0.0), -0.0));
        assert_eq!(fround(f64::INFINITY), f64::INFINITY);
        assert_eq!(f16round(65519.0), 65504.0);
        assert_eq!(f16round(65520.0), f64::INFINITY);
        assert_eq!(f16round(-65520.0), f64::NEG_INFINITY);
        assert_eq!(f16round(1.00048828125), 1.0);
        assert_eq!(f16round(1.0009765625), 1.0009765625);
        assert_eq!(f16round(2.0f64.powi(-24)), 2.0f64.powi(-24));
        assert_eq!(f16round(3e-8), 2.0f64.powi(-24));
        assert_eq!(f16round(2.9e-8), 0.0);
        assert!(same_bits(f16round(-1e-30), -0.0));
        assert!(same_bits(f16round(-0.0), -0.0));
        assert!(same_bits(f16round(f64::INFINITY), f64::INFINITY));
        assert!(f16round(f64::NAN).is_nan());
    }

    #[test]
    fn min_max_and_hypot_handle_zero_and_nonfinite() {
        let triple = [
            0.000061005353927612305,
            0.00004202219187282026,
            0.000026232302188873292,
        ];
        assert_eq!(hypot(&triple).to_bits(), 0x3f14_99c5_67cd_8cde);
        assert_eq!(
            hypot(&[-0.5, 1526.8140296446397, -0.215, -0.165]).to_bits(),
            0x4097_db41_acc1_1927
        );
        assert_eq!(
            hypot(&[f64::INFINITY, f64::NAN, 1.0]).to_bits(),
            0x7ff0_0000_0000_0000
        );
        assert_eq!(max(&[]), f64::NEG_INFINITY);
        assert_eq!(min(&[]), f64::INFINITY);
        assert_eq!(max(&[1.0, -2.0, 3.0]), 3.0);
        assert_eq!(min(&[1.0, -2.0, 3.0]), -2.0);
        assert!(same_bits(max(&[-0.0, 0.0]), 0.0));
        assert!(max(&[-0.0, 0.0]).is_sign_positive());
        assert!(min(&[0.0, -0.0]).is_sign_negative());
        assert!(min(&[-0.0, 0.0]).is_sign_negative());
        assert!(max(&[1.0, f64::NAN]).is_nan());
        assert!(min(&[1.0, f64::NAN]).is_nan());
        assert!(same_bits(max(&[-0.0]), -0.0));
        assert_eq!(hypot(&[]), 0.0);
        assert!(same_bits(hypot(&[-0.0, -0.0]), 0.0));
        assert_eq!(hypot(&[3.0, 4.0]), 5.0);
        assert_eq!(hypot(&[f64::INFINITY, f64::NAN]), f64::INFINITY);
        assert!(hypot(&[f64::NAN, 1.0]).is_nan());
        assert_eq!(hypot(&[1e300, 1e300]), 1e300 * 2.0_f64.sqrt());
        assert_eq!(imul(-1, 5), -5);
        assert_eq!(imul(2, 3), 6);
    }

    #[test]
    fn pow_exact_special_cases() {
        assert!(pow(f64::NAN, 1.0).is_nan());
        assert_eq!(pow(f64::NAN, 0.0), 1.0);
        assert_eq!(pow(f64::NAN, -0.0), 1.0);
        assert!(pow(f64::NAN, f64::INFINITY).is_nan());
        assert_eq!(pow(2.0, 3.0), 8.0);
        assert_eq!(pow(-2.0, 3.0), -8.0);
        assert_eq!(pow(-2.0, 2.0), 4.0);
        assert!(pow(-2.0, 0.5).is_nan());
        assert!(pow(1.0, f64::INFINITY).is_nan());
        assert!(pow(-1.0, f64::INFINITY).is_nan());
        assert!(pow(1.0, f64::NEG_INFINITY).is_nan());
        assert_eq!(pow(2.0, f64::INFINITY), f64::INFINITY);
        assert_eq!(pow(2.0, f64::NEG_INFINITY), 0.0);
        assert_eq!(pow(0.5, f64::INFINITY), 0.0);
        assert_eq!(pow(0.5, f64::NEG_INFINITY), f64::INFINITY);
        assert_eq!(pow(f64::INFINITY, 2.0), f64::INFINITY);
        assert_eq!(pow(f64::INFINITY, -2.0), 0.0);
        assert_eq!(pow(f64::NEG_INFINITY, 3.0), f64::NEG_INFINITY);
        assert_eq!(pow(f64::NEG_INFINITY, 2.0), f64::INFINITY);
        assert_eq!(pow(f64::NEG_INFINITY, -3.0), -0.0);
        assert!(same_bits(pow(f64::NEG_INFINITY, -3.0), -0.0));
        assert_eq!(pow(f64::NEG_INFINITY, -2.0), 0.0);
        assert_eq!(pow(0.0, 3.0), 0.0);
        assert_eq!(pow(-0.0, 3.0), -0.0);
        assert!(same_bits(pow(-0.0, 3.0), -0.0));
        assert_eq!(pow(-0.0, 2.0), 0.0);
        assert_eq!(pow(0.0, -3.0), f64::INFINITY);
        assert_eq!(pow(-0.0, -3.0), f64::NEG_INFINITY);
        assert_eq!(pow(-0.0, -2.0), f64::INFINITY);
        assert_eq!(pow(2.0, 0.0), 1.0);
    }

    #[test]
    fn sum_precise_states_and_exact_rounding() {
        assert!(same_bits(sum_precise(&[]), -0.0));
        assert!(same_bits(sum_precise(&[-0.0]), -0.0));
        assert_eq!(sum_precise(&[-0.0, 0.0]), 0.0);
        assert!(sum_precise(&[f64::INFINITY, f64::NEG_INFINITY]).is_nan());
        assert!(sum_precise(&[f64::NAN, f64::INFINITY]).is_nan());
        assert_eq!(sum_precise(&[f64::INFINITY, 1.0]), f64::INFINITY);
        assert_eq!(sum_precise(&[f64::NEG_INFINITY, 1.0]), f64::NEG_INFINITY);
        assert_eq!(sum_precise(&[1.0, 2.0, 3.0]), 6.0);
        assert_eq!(sum_precise(&[1e308, 1e308, -1e308]), 1e308);
        assert_eq!(sum_precise(&[1e100, 1.0, -1e100]), 1.0);
        assert_eq!(sum_precise(&[0.5, 0.25, 0.125]), 0.875);
        assert_eq!(sum_precise(&[1.0, 2.0f64.powi(-53)]), 1.0);
        assert_eq!(
            sum_precise(&[1.0, 2.0f64.powi(-53), f64::from_bits(1)]),
            1.0 + 2.0f64.powi(-52)
        );
        assert_eq!(sum_precise(&[f64::MAX, f64::MAX]), f64::INFINITY);
        assert_eq!(sum_precise(&[f64::MAX, -f64::MAX]), 0.0);
        let tiny = f64::from_bits(1);
        assert_eq!(sum_precise(&[tiny, tiny]), 2.0 * tiny);
        assert_eq!(sum_precise(&[tiny, -tiny]), 0.0);
    }
}
