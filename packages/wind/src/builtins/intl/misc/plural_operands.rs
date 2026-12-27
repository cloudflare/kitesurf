// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Plural categories of numbers. They depend on how a number is written, so it is rounded in the
//! same way as for its text.

use super::super::LocaleId;
use super::super::number_format::decimal::{Decimal, Limits, Rounded, zeros};
use super::plural_data::{Operands, Rules};

/// The options that change how a number is written.
/// `compact_auto` means that none of them sets the digits of compact notation.
#[derive(Clone, Copy, Debug)]
pub(in crate::builtins::intl) struct PluralOptions {
    pub(crate) notation: &'static str,
    pub(crate) limits: Limits,
    pub(crate) compact_auto: bool,
}

/// The category of a number that was rounded for its text already.
/// It must be in standard notation.
pub(in crate::builtins::intl) fn category(rules: &Rules, number: &Rounded) -> &'static str {
    rules.select(&Operands::of_digits(&number.integer, &number.fraction, 0))
}

#[optimize(size)]
fn compact_exponent(locale: &LocaleId, value: &Decimal) -> i32 {
    if value.is_zero() {
        return 0;
    }
    let magnitude = value.point - 1;
    match locale.language.as_str() {
        "ko" if magnitude >= 12 => 12,
        "ja" | "ko" | "zh" if magnitude >= 8 => 8,
        "ja" | "ko" | "zh" if magnitude >= 4 => 4,
        "ja" | "ko" | "zh" => 3,
        "en" if magnitude >= 5 && locale.region.as_deref() == Some("IN") => 5,
        _ => (magnitude.div_euclid(3) * 3).clamp(0, 12) as i32,
    }
}

fn saturate_i32(value: i64) -> i32 {
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// The operands of `number` times ten to the power of `exponent`.
/// Compact and scientific notation round a smaller number, but rules look at the full one.
#[optimize(size)]
fn scaled(number: Rounded, exponent: i32) -> Operands {
    let mut digits = number.integer;
    let point = digits.len() as i64 + i64::from(exponent);
    digits.extend(number.fraction);
    if point <= 0 {
        digits.insert_many(0, zeros(-point));
        return Operands::of_digits(b"0", &digits, exponent);
    }
    digits.extend(zeros(point - digits.len() as i64));
    let (integer, fraction) = digits.split_at(point as usize);
    Operands::of_digits(integer, fraction, exponent)
}

impl PluralOptions {
    pub(crate) const DEFAULT: Self = Self {
        notation: "standard",
        limits: Limits::DEFAULT,
        compact_auto: false,
    };

    pub(crate) fn select(&self, rules: &Rules, locale: &LocaleId, value: f64) -> &'static str {
        if !value.is_finite() {
            return "other";
        }
        rules.select(&self.operands(locale, value))
    }

    #[optimize(size)]
    fn operands(&self, locale: &LocaleId, value: f64) -> Operands {
        const EXACT: f64 = 1e15;
        let limits = &self.limits;
        let size = value.abs();
        let whole = size < EXACT && size.trunc() == size;
        let rounds_fractions = limits.max_sig == 0 && limits.increment == 1;
        if whole && rounds_fractions && self.notation == "standard" {
            let zeros = match limits.trailing_zero {
                "stripIfInteger" => 0,
                _ => limits.min_frac,
            };
            return Operands::of_integer(size as u64, zeros);
        }
        let number = Decimal::of(size);
        let negative = value.is_sign_negative();
        // Rounding can carry into another digit, as 999.9 thousand becomes a million. The number
        // is rounded again for each larger exponent until its digits fit.
        let (mut exponent, digits, step, largest) = match self.notation {
            "compact" => (compact_exponent(locale, &number), 3, 3, 12),
            "engineering" => {
                let power = (number.point - 1).div_euclid(3) * 3;
                (saturate_i32(power), 3, 3, i32::MAX)
            }
            "scientific" => (saturate_i32(number.point - 1), 1, 1, i32::MAX),
            _ => (0, i32::MAX, 0, 0),
        };
        loop {
            let rounded = self.rounded(&number, exponent, negative);
            if rounded.magnitude < i64::from(digits) || exponent >= largest {
                return scaled(rounded, exponent);
            }
            exponent += step;
        }
    }

    #[optimize(size)]
    fn rounded(&self, number: &Decimal, exponent: i32, negative: bool) -> Rounded {
        let mut number = number.clone();
        number.point -= i64::from(exponent);
        let limits = if self.compact_auto && self.notation == "compact" {
            let places = if number.is_zero() {
                0
            } else {
                3 - number.point
            };
            self.limits.with_fraction(places.clamp(0, 100) as u32)
        } else {
            self.limits
        };
        Rounded::new(number, &limits, negative)
    }
}
