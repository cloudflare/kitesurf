// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Plural operand construction for `Intl.PluralRules` and plural-form consumers.

use super::super::number_format::decimal::{
    Decimal, parse_decimal_text, quantize_increment, round_decimal,
};
use super::plural_data::{self, Operands};
use crate::builtins::number_ops::number_to_string;

pub(in crate::builtins::intl) struct OperandOptions<'a> {
    pub notation: &'a str,
    pub min_frac: u32,
    pub max_frac: u32,
    pub min_sig: u32,
    pub max_sig: u32,
    pub rounding_increment: u32,
    pub rounding_mode: &'a str,
    pub rounding_priority: &'a str,
    pub trailing_zero: &'a str,
    pub compact_auto: bool,
}

impl<'a> OperandOptions<'a> {
    pub(in crate::builtins::intl) fn defaults() -> Self {
        Self {
            notation: "standard",
            min_frac: 0,
            max_frac: 3,
            min_sig: 0,
            max_sig: 0,
            rounding_increment: 1,
            rounding_mode: "halfExpand",
            rounding_priority: "auto",
            trailing_zero: "auto",
            compact_auto: false,
        }
    }
}

struct OwnedOperands {
    integer: String,
    fraction: String,
    exponent: i32,
}

struct RoundedCoefficient {
    integer: String,
    fraction: String,
    magnitude: i32,
}

fn compact_max_frac(dec: &Decimal) -> u32 {
    if dec.digits.len() == 1 && dec.digits[0] == 0 {
        return 0;
    }
    let magnitude = dec.point - 1;
    (2 - magnitude).clamp(0, 100) as u32
}

fn compact_exponent(locale: &str, value: &Decimal) -> i32 {
    if value.digits.len() == 1 && value.digits[0] == 0 {
        return 0;
    }
    let parsed = crate::builtins::intl::canonicalize_tag(locale);
    let language = parsed
        .as_ref()
        .map(|item| item.language.as_str())
        .unwrap_or("en");
    let region = parsed
        .as_ref()
        .and_then(|item| item.region.as_deref())
        .unwrap_or("");
    let magnitude = value.point - 1;
    if matches!(language, "ja" | "ko" | "zh") {
        return match language {
            "ko" if magnitude >= 12 => 12,
            "ko" if magnitude >= 8 => 8,
            "ko" if magnitude >= 4 => 4,
            "ko" => 3,
            _ if magnitude >= 8 => 8,
            _ if magnitude >= 4 => 4,
            _ => 3,
        };
    }
    if language == "en" && region == "IN" && magnitude >= 5 {
        return 5;
    }
    ((magnitude.div_euclid(3)) * 3).clamp(0, 12)
}

fn shift_point(dec: &Decimal, exponent: i32) -> Decimal {
    Decimal {
        digits: dec.digits.clone(),
        point: dec.point - exponent,
    }
}

fn fixed_strings(dec: &Decimal, min_frac: u32, min_sig: u32, family_sig: bool) -> (String, String) {
    let mut dec = dec.clone();
    if dec.digits.len() == 1 && dec.digits[0] == 0 {
        dec.point = 1;
    }
    let digits_len = dec.digits.len() as i32;
    let point = dec.point;
    let int_digits = if point <= 0 {
        "0".to_owned()
    } else if point >= digits_len {
        let mut text: String = dec
            .digits
            .iter()
            .map(|digit| (b'0' + digit) as char)
            .collect();
        text.push_str(&"0".repeat((point - digits_len) as usize));
        text
    } else {
        dec.digits[..point as usize]
            .iter()
            .map(|digit| (b'0' + digit) as char)
            .collect()
    };
    let mut frac_digits = if point >= digits_len {
        String::new()
    } else if point < 0 {
        let mut text = "0".repeat((-point) as usize);
        for digit in &dec.digits {
            text.push((b'0' + digit) as char);
        }
        text
    } else {
        dec.digits[point as usize..]
            .iter()
            .map(|digit| (b'0' + digit) as char)
            .collect()
    };
    if family_sig {
        let mut sig_count = 0usize;
        let mut seen = false;
        for ch in int_digits.chars() {
            seen = seen || ch != '0';
            if seen {
                sig_count += 1;
            }
        }
        if !seen {
            sig_count = 1;
        }
        for ch in frac_digits.chars() {
            seen = seen || ch != '0';
            if seen {
                sig_count += 1;
            }
        }
        while sig_count < min_sig as usize {
            frac_digits.push('0');
            sig_count += 1;
        }
        if frac_digits.is_empty() && int_digits == "0" && min_sig > 1 {
            for _ in 1..min_sig {
                frac_digits.push('0');
            }
        }
    } else {
        while frac_digits.len() < min_frac as usize {
            frac_digits.push('0');
        }
    }
    (int_digits, frac_digits)
}

fn round_coefficient(
    original: &Decimal,
    exponent: i32,
    options: &OperandOptions<'_>,
    negative: bool,
    compact_auto: bool,
) -> RoundedCoefficient {
    let mut dec = shift_point(original, exponent);
    let mut min_frac = options.min_frac;
    let mut max_frac = options.max_frac;
    let mut min_sig = options.min_sig;
    let mut max_sig = options.max_sig;
    let mut rounding_priority = options.rounding_priority;
    if compact_auto {
        min_frac = 0;
        max_frac = compact_max_frac(&dec);
        min_sig = 0;
        max_sig = 0;
        rounding_priority = "auto";
    }
    let uses_sig = max_sig > 0;
    let uses_frac = min_frac > 0 || max_frac > 0 || rounding_priority != "auto";
    let mut keep_sig: Option<i32> = None;
    let mut keep_frac: Option<i32> = None;
    if uses_sig {
        keep_sig = Some(max_sig as i32);
    }
    if uses_frac || !uses_sig {
        keep_frac = Some(dec.point + max_frac as i32);
    }
    let (keep, family_sig) = match (keep_sig, keep_frac) {
        (Some(sig), Some(frac)) => match rounding_priority {
            "morePrecision" => {
                if sig >= frac {
                    (Some(sig), true)
                } else {
                    (Some(frac), false)
                }
            }
            "lessPrecision" => {
                if sig < frac {
                    (Some(sig), true)
                } else {
                    (Some(frac), false)
                }
            }
            _ => (Some(sig), true),
        },
        (Some(sig), None) => (Some(sig), true),
        (None, Some(frac)) => (Some(frac), false),
        (None, None) => (None, false),
    };
    if let Some(keep) = keep {
        if options.rounding_increment > 1 && max_sig == 0 {
            quantize_increment(
                &mut dec,
                options.rounding_increment,
                max_frac,
                negative,
                options.rounding_mode,
            );
        } else {
            round_decimal(&mut dec, keep, options.rounding_mode, !negative);
        }
    }
    let (mut integer, mut fraction) =
        fixed_strings(&dec, min_frac, min_sig, uses_sig && family_sig);
    if options.trailing_zero == "stripIfInteger" && fraction.chars().all(|ch| ch == '0') {
        fraction.clear();
    }
    if integer.is_empty() {
        integer.push('0');
    }
    let magnitude = if dec.digits.len() == 1 && dec.digits[0] == 0 {
        i32::MIN
    } else {
        dec.point - 1
    };
    RoundedCoefficient {
        integer,
        fraction,
        magnitude,
    }
}

fn shift_strings(integer: &str, fraction: &str, exponent: i32) -> (String, String) {
    if exponent == 0 {
        return (integer.to_owned(), fraction.to_owned());
    }
    let mut digits = String::with_capacity(integer.len() + fraction.len());
    digits.push_str(integer);
    digits.push_str(fraction);
    let point = integer.len() as i32 + exponent;
    if point <= 0 {
        let mut frac = "0".repeat((-point) as usize);
        frac.push_str(&digits);
        ("0".to_owned(), frac)
    } else if point as usize >= digits.len() {
        let mut integer = digits;
        let pad = point as usize - integer.len();
        integer.push_str(&"0".repeat(pad));
        (integer, String::new())
    } else {
        let split = point as usize;
        (digits[..split].to_owned(), digits[split..].to_owned())
    }
}

fn compute_operands(
    locale: &str,
    value: f64,
    options: &OperandOptions<'_>,
) -> Option<OwnedOperands> {
    if !value.is_finite() {
        return None;
    }
    let negative = value.is_sign_negative();
    let abs = if negative { -value } else { value };
    let text = number_to_string(abs, 10);
    let original = parse_decimal_text(&text).unwrap_or(Decimal {
        digits: vec![0],
        point: 1,
    });
    let zero = original.digits.len() == 1 && original.digits[0] == 0;
    let (rounded, exponent) = if options.notation == "compact" {
        let mut exponent = compact_exponent(locale, &original);
        loop {
            let rounded =
                round_coefficient(&original, exponent, options, negative, options.compact_auto);
            if rounded.magnitude >= 3 && exponent < 12 {
                exponent += 3;
                continue;
            }
            break (rounded, exponent);
        }
    } else if options.notation == "scientific" || options.notation == "engineering" {
        let engineering = options.notation == "engineering";
        let mut exponent = if zero {
            0
        } else if engineering {
            (original.point - 1).div_euclid(3) * 3
        } else {
            original.point - 1
        };
        loop {
            let rounded = round_coefficient(&original, exponent, options, negative, false);
            let overflow = if engineering {
                rounded.magnitude >= 3
            } else {
                rounded.magnitude >= 1
            };
            if overflow {
                exponent += if engineering { 3 } else { 1 };
                continue;
            }
            break (rounded, exponent);
        }
    } else {
        (round_coefficient(&original, 0, options, negative, false), 0)
    };
    let (integer, fraction) = shift_strings(&rounded.integer, &rounded.fraction, exponent);
    Some(OwnedOperands {
        integer,
        fraction,
        exponent,
    })
}

pub(in crate::builtins::intl) fn select(
    locale: &str,
    kind: &str,
    value: f64,
    options: &OperandOptions<'_>,
) -> &'static str {
    let Some(owned) = compute_operands(locale, value, options) else {
        return "other";
    };
    let operands = Operands {
        integer: &owned.integer,
        fraction: &owned.fraction,
        exponent: owned.exponent,
    };
    plural_data::select(plural_data::ruleset_id(locale, kind), &operands)
}

pub(in crate::builtins::intl) fn select_default(
    locale: &str,
    kind: &str,
    value: f64,
) -> &'static str {
    select(locale, kind, value, &OperandOptions::defaults())
}
