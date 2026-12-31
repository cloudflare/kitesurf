// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Digits of numbers that fit in machine integers. These are nearly all numbers that a script
//! turns into text, and they need neither tables nor memory from the heap.

use super::{decode_positive, digit_char};

/// The two digits of every number below 100, for decimal output that writes two at a time.
pub(crate) const DIGIT_PAIRS: &[u8; 200] = b"00010203040506070809101112131415161718192021222324252627282930313233343536373839404142434445464748495051525354555657585960616263646566676869707172737475767778798081828384858687888990919293949596979899";

pub(crate) const INT_DIGITS: usize = 33; // 32 binary digits and the sign
pub(crate) const FIXED_DIGITS: usize = 22; // the 20 digits of a `u64`, the sign and the point

/// Writes an integer into a buffer on the stack, as most of them become part of a longer text.
/// Inlined so that the usual radix of 10 divides by a constant.
#[inline(always)]
pub(crate) fn int_digits(value: i32, radix: u32, buffer: &mut [u8; INT_DIGITS]) -> &[u8] {
    let mut start = buffer.len();
    let mut rest = value.unsigned_abs();
    if radix == 10 {
        // Two digits per division, and a division by a constant is only a multiplication.
        while rest >= 100 {
            let pair = (rest % 100) as usize * 2;
            rest /= 100;
            start -= 2;
            buffer[start] = DIGIT_PAIRS[pair];
            buffer[start + 1] = DIGIT_PAIRS[pair + 1];
        }
        if rest >= 10 {
            let pair = rest as usize * 2;
            start -= 2;
            buffer[start] = DIGIT_PAIRS[pair];
            buffer[start + 1] = DIGIT_PAIRS[pair + 1];
        } else {
            start -= 1;
            buffer[start] = b'0' + rest as u8;
        }
    } else {
        loop {
            start -= 1;
            buffer[start] = digit_char((rest % radix) as u8);
            rest /= radix;
            if rest == 0 {
                break;
            }
        }
    }
    if value < 0 {
        start -= 1;
        buffer[start] = b'-';
    }
    &buffer[start..]
}

/// `toFixed` for few digits and values below 2^52, where the exact quotient fits in integers.
/// The general way needs big integers, whose memory comes from the heap.
pub(crate) fn short_fixed(
    value: f64,
    digits: u32,
    buffer: &mut [u8; FIXED_DIGITS],
) -> Option<&[u8]> {
    let (mantissa, exponent) = decode_positive(value.abs());
    let shift = u32::try_from(-exponent).ok().filter(|&shift| shift > 0)?;
    if digits > 10 {
        return None;
    }
    // A value with a larger shift rounds to zero, and so it does with this one. Adding half of
    // the divisor rounds ties away from zero, as the larger of two candidates must win.
    let shift = shift.min(120);
    let mut rest = if digits <= 3 {
        // The 53 bits of the mantissa leave room for these, and Wasm has to call a function for
        // everything with 128 bits.
        let scaled = mantissa * 10u64.pow(digits);
        let rounded = scaled + (1 << (shift.min(63) - 1));
        if shift < 64 { rounded >> shift } else { 0 }
    } else {
        let scaled = u128::from(mantissa) * u128::from(10u64.pow(digits));
        u64::try_from((scaled + (1 << (shift - 1))) >> shift).ok()?
    };
    let mut start = buffer.len();
    let mut written = 0;
    while rest != 0 || written <= digits {
        if written == digits && digits != 0 {
            start -= 1;
            buffer[start] = b'.';
        }
        start -= 1;
        // Dividing 32 bits by ten is a multiplication, and for 64 bits it is a real division.
        let digit = if let Ok(small) = u32::try_from(rest) {
            rest = u64::from(small / 10);
            small % 10
        } else {
            let digit = rest % 10;
            rest /= 10;
            digit as u32
        };
        buffer[start] = b'0' + digit as u8;
        written += 1;
    }
    if value < 0.0 {
        start -= 1;
        buffer[start] = b'-';
    }
    Some(&buffer[start..])
}

#[cfg(test)]
mod tests {
    use super::super::number_to_string;
    #[cfg(feature = "local-number-formatters")]
    use super::super::to_fixed;
    use super::*;
    use alloc::string::ToString;
    use alloc::vec::Vec;
    #[cfg(feature = "local-number-formatters")]
    use alloc::vec;

    #[cfg(feature = "local-number-formatters")]
    #[test]
    fn short_fixed_agrees_with_the_general_formatter() {
        let mut values = vec![0.0, -0.0, 0.5, 1.5, 2.5, 1.005, 1.255, 8.345, 1e-7, 5e-324];
        values.extend([0.05, 999.995, 1e21, 4503599627370495.5, 4503599627370496.0]);
        values.extend([f64::NAN, f64::INFINITY, f64::MAX, 123456789.987654]);
        values.extend((0..400).map(|index| f64::from(index) / 7.0));
        values.extend((0..400).map(|index| f64::from(index) / 8.0));
        values.extend((-60..60).map(|power| 1.7 * 2f64.powi(power)));
        let mut short = 0;
        for value in values.iter().flat_map(|&value| [value, -value]) {
            for digits in 0..=11 {
                let mut buffer = [0; FIXED_DIGITS];
                let Some(text) = short_fixed(value, digits, &mut buffer) else {
                    continue;
                };
                short += 1;
                let expected = to_fixed(value, digits).unwrap();
                assert_eq!(text, expected.as_bytes(), "{value} with {digits}");
            }
        }
        assert!(short > 15_000, "{short}");
    }

    #[cfg(feature = "local-number-formatters")]
    #[test]
    fn int_digits_agree_with_the_general_formatter() {
        for value in [0, 7, -7, 10, 255, -4096, 1_000_000, i32::MAX, i32::MIN] {
            for radix in 2..=36u8 {
                let mut buffer = [0; INT_DIGITS];
                let text = int_digits(value, u32::from(radix), &mut buffer);
                let expected = if radix == 10 {
                    value.to_string()
                } else {
                    number_to_string(f64::from(value), radix)
                };
                assert_eq!(text, expected.as_bytes(), "{value} in base {radix}");
            }
        }
    }

    #[test]
    fn int_digits_decimal_matches_i32_text() {
        let mut values: Vec<i32> = (-1000..=1000).collect();
        values.extend([9, 10, 99, 100, 999, 1000, 9999, 10_000, i32::MAX, i32::MIN]);
        values.extend([-9, -10, -99, -100, -999, -1000, -9999, -10_000]);
        for value in values {
            let mut buffer = [0; INT_DIGITS];
            let text = int_digits(value, 10, &mut buffer);
            assert_eq!(text, value.to_string().as_bytes(), "{value}");
        }
        assert_eq!(number_to_string(0.0, 10), "0");
        assert_eq!(number_to_string(-0.0, 10), "0");
    }
}
