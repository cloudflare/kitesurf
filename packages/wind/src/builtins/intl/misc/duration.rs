// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Duration parsing and value normalization for `Intl.DurationFormat`.

use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

#[cfg(feature = "temporal")]
use crate::builtins::temporal;
use super::super::{Host, get_prop};
use crate::builtins::{R, err, to_num, to_text};
use crate::error::ErrorKind;
use crate::platform::math;
use crate::value::Value;
use crate::vm::Vm;

pub(in super::super) const DURATION_UNITS: [&str; 10] = [
    "years",
    "months",
    "weeks",
    "days",
    "hours",
    "minutes",
    "seconds",
    "milliseconds",
    "microseconds",
    "nanoseconds",
];

fn parse_duration_string(text: &str) -> Option<(Vec<f64>, bool)> {
    let trimmed = text.trim();
    let (negative, rest) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest)
    } else {
        (false, trimmed)
    };
    let mut rest = rest.strip_prefix('P')?;
    if rest.is_empty() {
        return None;
    }
    let mut values = vec![0.0f64; 10];
    let mut in_time = false;
    let mut last_order = 0u8;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('T') {
            if in_time {
                return None;
            }
            in_time = true;
            rest = after;
            if rest.is_empty() {
                return None;
            }
            continue;
        }
        let digit_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_len == 0 {
            return None;
        }
        let integer_part = &rest[..digit_len];
        let after_integer = &rest[digit_len..];
        let (number_text, after_number) = if let Some(after_dot) = after_integer.strip_prefix('.') {
            let frac_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
            if frac_len == 0 {
                return None;
            }
            (&rest[..digit_len + 1 + frac_len], &after_dot[frac_len..])
        } else {
            (integer_part, after_integer)
        };
        let designator = after_number.chars().next()?;
        rest = &after_number[designator.len_utf8()..];
        let order = match (in_time, designator) {
            (false, 'Y') => 1,
            (false, 'M') => 2,
            (false, 'W') => 3,
            (false, 'D') => 4,
            (true, 'H') => 5,
            (true, 'M') => 6,
            (true, 'S') => 7,
            _ => return None,
        };
        if order <= last_order {
            return None;
        }
        last_order = order;
        match designator {
            'S' => {
                let (whole, fraction) = match number_text.split_once('.') {
                    Some((whole, fraction)) => (whole, Some(fraction)),
                    None => (number_text, None),
                };
                let seconds: f64 = whole.parse().ok()?;
                values[6] = if negative { -seconds } else { seconds };
                if let Some(fraction) = fraction {
                    if fraction.len() > 9 {
                        return None;
                    }
                    let mut padded = fraction.to_owned();
                    while padded.len() < 9 {
                        padded.push('0');
                    }
                    let ms: f64 = padded[0..3].parse().ok()?;
                    let us: f64 = padded[3..6].parse().ok()?;
                    let ns: f64 = padded[6..9].parse().ok()?;
                    values[7] = if negative { -ms } else { ms };
                    values[8] = if negative { -us } else { us };
                    values[9] = if negative { -ns } else { ns };
                }
            }
            _ => {
                if number_text.contains('.') {
                    return None;
                }
                let index = match (in_time, designator) {
                    (false, 'Y') => 0,
                    (false, 'M') => 1,
                    (false, 'W') => 2,
                    (false, 'D') => 3,
                    (true, 'H') => 4,
                    (true, 'M') => 5,
                    _ => return None,
                };
                let value: f64 = number_text.parse().ok()?;
                values[index] = if negative { -value } else { value };
            }
        }
    }
    Some((values, negative))
}

#[cfg(feature = "temporal")]
fn temporal_duration_values(vm: &mut Vm, input: Value) -> Option<Vec<f64>> {
    let state = temporal::instance_state(vm, input, temporal::TAG_DURATION)?;
    let values: Vec<f64> = state
        .split(';')
        .filter_map(|part| part.parse::<f64>().ok())
        .collect();
    if values.len() == 10 {
        Some(values)
    } else {
        None
    }
}
#[cfg(not(feature = "temporal"))]
fn temporal_duration_values(_vm: &mut Vm, _input: Value) -> Option<Vec<f64>> {
    None
}
pub(in super::super) fn duration_values(vm: &mut Vm, host: Host<'_>, input: Value) -> R<Vec<f64>> {
    let values = if input.is_string() {
        let text = to_text(vm, host, input)?;
        parse_duration_string(&text)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid duration string"))?
            .0
    } else if let Some(values) = temporal_duration_values(vm, input) {
        values
    } else if input.is_object() {
        let mut values = vec![0.0f64; 10];
        let mut any = false;
        let mut sign_seen = false;
        let mut negative = false;
        for (index, unit) in DURATION_UNITS.iter().enumerate() {
            let raw = get_prop(vm, host, input, unit)?;
            if raw.is_undefined() {
                continue;
            }
            any = true;
            let number = to_num(vm, host, raw)?;
            if !number.is_finite() || math::fract(number) != 0.0 {
                return Err(err(ErrorKind::RangeError, "invalid duration value"));
            }
            let number = if number == 0.0 { 0.0 } else { number };
            if number != 0.0 {
                if !sign_seen {
                    negative = number < 0.0;
                    sign_seen = true;
                } else if (number < 0.0) != negative {
                    return Err(err(ErrorKind::RangeError, "mixed sign duration"));
                }
            }
            values[index] = number;
        }
        if !any {
            return Err(err(
                ErrorKind::TypeError,
                "duration must have at least one field",
            ));
        }
        values
    } else {
        return Err(err(
            ErrorKind::TypeError,
            "duration must be an object or string",
        ));
    };
    for value in &values[..3] {
        if value.abs() >= 4_294_967_296.0 {
            return Err(err(
                ErrorKind::RangeError,
                "duration years, months or weeks out of range",
            ));
        }
    }
    let mut sign_seen = false;
    let mut negative = false;
    for value in &values {
        if *value != 0.0 {
            if !sign_seen {
                negative = *value < 0.0;
                sign_seen = true;
            } else if (*value < 0.0) != negative {
                return Err(err(ErrorKind::RangeError, "mixed sign duration"));
            }
        }
    }
    let mut total: i128 = 0;
    for (index, multiplier) in [
        (3usize, 86_400i128),
        (4, 3_600),
        (5, 60),
        (6, 1),
        (7, 1),
        (8, 1),
        (9, 1),
    ]
    .into_iter()
    {
        let scale = match index {
            3..=6 => 1_000_000_000i128,
            7 => 1_000_000,
            8 => 1_000,
            _ => 1,
        };
        let value = values[index];
        if !value.is_finite() || value.abs() >= 1.7e30 {
            return Err(err(ErrorKind::RangeError, "duration out of range"));
        }
        let Some(component) = (value as i128)
            .checked_mul(multiplier)
            .and_then(|amount| amount.checked_mul(scale))
        else {
            return Err(err(ErrorKind::RangeError, "duration out of range"));
        };
        let Some(next) = total.checked_add(component) else {
            return Err(err(ErrorKind::RangeError, "duration out of range"));
        };
        total = next;
    }
    const LIMIT: i128 = 9_007_199_254_740_992 * 1_000_000_000;
    if total.abs() >= LIMIT {
        return Err(err(ErrorKind::RangeError, "duration out of range"));
    }
    Ok(values)
}

pub(in super::super) fn duration_fractional_text(values: &[f64], exponent: usize) -> String {
    let units: i128 = match exponent {
        9 => {
            values[6] as i128 * 1_000_000_000
                + values[7] as i128 * 1_000_000
                + values[8] as i128 * 1_000
                + values[9] as i128
        }
        6 => values[7] as i128 * 1_000_000 + values[8] as i128 * 1_000 + values[9] as i128,
        _ => values[8] as i128 * 1_000 + values[9] as i128,
    };
    let divisor = 10i128.pow(exponent as u32);
    let whole = units / divisor;
    let fraction = (units % divisor).abs();
    format!("{whole}.{fraction:0width$}", width = exponent)
}
