// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Numeric decimal parsing, rounding, grouping, and digit localization.

use super::{Config, digit_map, locale_separators, localize_digits};

pub(super) fn zero_decimal() -> Decimal {
    Decimal {
        digits: vec![0],
        point: 1,
    }
}

#[derive(Clone, Debug)]
pub(in crate::builtins::intl) struct Decimal {
    pub(in crate::builtins::intl) digits: Vec<u8>,
    pub(in crate::builtins::intl) point: i32,
}
pub(in crate::builtins::intl) fn parse_decimal_text(text: &str) -> Option<Decimal> {
    let text = text.trim();
    let rest = text
        .strip_prefix('-')
        .or_else(|| text.strip_prefix('+'))
        .unwrap_or(text);
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(pos) => (&rest[..pos], rest[pos + 1..].parse::<i32>().ok()?),
        None => (rest, 0),
    };
    let mut digits = Vec::new();
    let mut point = None;
    for ch in mantissa.chars() {
        if ch == '.' {
            if point.is_some() {
                return None;
            }
            point = Some(digits.len() as i32);
        } else if ch.is_ascii_digit() {
            digits.push(ch as u8 - b'0');
        } else {
            return None;
        }
    }
    let mut point = point.unwrap_or(digits.len() as i32) + exponent;
    let first = digits.iter().position(|&d| d != 0).unwrap_or(digits.len());
    if first == digits.len() {
        return Some(Decimal {
            digits: vec![0],
            point: 1,
        });
    }
    digits.drain(..first);
    point -= first as i32;
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
    }
    Some(Decimal { digits, point })
}
pub(in crate::builtins::intl) fn round_decimal(
    dec: &mut Decimal,
    keep: i32,
    mode: &str,
    positive: bool,
) {
    if dec.digits.len() == 1 && dec.digits[0] == 0 {
        return;
    }
    let len = dec.digits.len() as i32;
    if keep >= len {
        return;
    }
    let round_digit = if keep >= 0 && (keep as usize) < dec.digits.len() {
        Some(dec.digits[keep as usize])
    } else {
        Some(0)
    };
    let rest_nonzero = if keep >= 0 && (keep as usize) < dec.digits.len() {
        dec.digits[(keep as usize + 1)..].iter().any(|&d| d != 0)
    } else {
        dec.digits.iter().any(|&d| d != 0)
    };
    let last_kept = if keep > 0 && (keep as usize - 1) < dec.digits.len() {
        dec.digits[keep as usize - 1]
    } else {
        0
    };
    let digit = round_digit.unwrap_or(0);
    let (gt, eq) = (digit > 5, digit == 5);
    let up = match mode {
        "trunc" => false,
        "expand" => digit > 0 || rest_nonzero,
        "ceil" => positive && (digit > 0 || rest_nonzero),
        "floor" => !positive && (digit > 0 || rest_nonzero),
        "halfExpand" => gt || eq,
        "halfTrunc" => gt,
        "halfEven" => gt || (eq && (rest_nonzero || last_kept % 2 == 1)),
        "halfCeil" => gt || (eq && (rest_nonzero || positive)),
        "halfFloor" => gt || (eq && (rest_nonzero || !positive)),
        _ => gt || eq,
    };
    if keep <= 0 {
        if keep == 0 && up {
            let new_point = dec.point - keep + 1;
            dec.digits = vec![1];
            dec.point = new_point;
        } else {
            dec.digits = vec![0];
            dec.point = 1;
        }
        return;
    }
    let keep_usize = keep as usize;
    dec.digits.truncate(keep_usize);
    if up {
        let mut idx = keep_usize;
        loop {
            if idx == 0 {
                dec.digits.insert(0, 1);
                dec.point += 1;
                break;
            }
            idx -= 1;
            if dec.digits[idx] < 9 {
                dec.digits[idx] += 1;
                break;
            }
            dec.digits[idx] = 0;
        }
    }
    while dec.digits.len() > 1 && dec.digits.last() == Some(&0) {
        dec.digits.pop();
    }
}
pub(super) fn format_number_parts(
    config: &Config,
    value: &Decimal,
    negative: bool,
) -> (Vec<(String, String)>, bool) {
    let (decimal_sep, group_sep, indian) = locale_separators(&config.locale);
    let map = digit_map(&config.numbering_system);
    let mut dec = value.clone();
    if dec.digits.len() == 1 && dec.digits[0] == 0 {
        dec.point = 1;
    }
    let uses_sig = config.max_sig > 0;
    let uses_frac =
        config.min_frac > 0 || config.max_frac > 0 || config.rounding_priority != "auto";
    let mut keep_sig: Option<i32> = None;
    let mut keep_frac: Option<i32> = None;
    if uses_sig {
        keep_sig = Some(config.max_sig as i32);
    }
    if uses_frac || !uses_sig {
        keep_frac = Some(dec.point + config.max_frac as i32);
    }
    let (keep, family_sig) = match (keep_sig, keep_frac) {
        (Some(sig), Some(frac)) => match config.rounding_priority.as_str() {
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
        if config.rounding_increment > 1 && config.max_sig == 0 {
            quantize_increment(
                &mut dec,
                config.rounding_increment,
                config.max_frac,
                negative,
                &config.rounding_mode,
            );
        } else {
            round_decimal(&mut dec, keep, &config.rounding_mode, !negative);
        }
    }
    let rounded_zero = dec.digits.len() == 1 && dec.digits[0] == 0;
    let digits_len = dec.digits.len() as i32;
    let point = dec.point;
    let mut int_digits = if point <= 0 {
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
    while int_digits.len() < config.min_int as usize {
        int_digits.insert(0, '0');
    }
    if uses_sig && family_sig {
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
        while sig_count < config.min_sig as usize {
            frac_digits.push('0');
            sig_count += 1;
        }
        if frac_digits.is_empty() && int_digits == "0" && config.min_sig > 1 {
            for _ in 1..config.min_sig {
                frac_digits.push('0');
            }
        }
    } else {
        while frac_digits.len() < config.min_frac as usize {
            frac_digits.push('0');
        }
    }
    if config.trailing_zero == "stripIfInteger" && frac_digits.chars().all(|c| c == '0') {
        frac_digits.clear();
    }
    let localize = |text: &str| localize_digits(text, &map);
    let mut parts: Vec<(String, String)> = Vec::new();
    let polish_min2 = config.locale.split('-').next() == Some("pl");
    let grouping = match config.use_grouping.as_str() {
        "false" => false,
        "always" => int_digits.len() > 3,
        "min2" => int_digits.len() > 4,
        _ => int_digits.len() > if polish_min2 { 4 } else { 3 },
    };
    let groups: Vec<&str> = if grouping {
        split_groups(&int_digits, indian)
    } else {
        vec![int_digits.as_str()]
    };
    for (index, group) in groups.iter().enumerate() {
        if index > 0 {
            parts.push(("group".to_owned(), group_sep.clone()));
        }
        parts.push(("integer".to_owned(), localize(group)));
    }
    if !frac_digits.is_empty() {
        parts.push(("decimal".to_owned(), decimal_sep));
        parts.push(("fraction".to_owned(), localize(&frac_digits)));
    }
    (parts, rounded_zero)
}
fn split_groups(int_digits: &str, indian: bool) -> Vec<&str> {
    let len = int_digits.len();
    let mut groups = Vec::new();
    if indian {
        if len > 3 {
            groups.push(&int_digits[len - 3..]);
            let mut end = len - 3;
            while end > 2 {
                end -= 2;
                groups.push(&int_digits[end..end + 2]);
            }
            if end > 0 {
                groups.push(&int_digits[..end]);
            }
            groups.reverse();
            return groups;
        }
        return vec![int_digits];
    }
    let mut end = len;
    while end > 3 {
        groups.push(&int_digits[end - 3..end]);
        end -= 3;
    }
    groups.push(&int_digits[..end]);
    groups.reverse();
    groups
}
fn decimal_scaled_int(dec: &Decimal, max_frac: u32) -> Option<i128> {
    let shift = dec.point + max_frac as i32 - dec.digits.len() as i32;
    let mut text: String = dec
        .digits
        .iter()
        .map(|digit| (b'0' + digit) as char)
        .collect();
    if shift >= 0 {
        text.push_str(&"0".repeat(shift as usize));
    } else {
        let cut = (-shift) as usize;
        if cut >= text.len() {
            text = "0".to_owned();
        } else {
            text.truncate(text.len() - cut);
        }
    }
    text.parse::<i128>().ok()
}
pub(in crate::builtins::intl) fn quantize_increment(
    dec: &mut Decimal,
    increment: u32,
    max_frac: u32,
    negative: bool,
    mode: &str,
) {
    if max_frac > 18 {
        return;
    }
    let _ = decimal_scaled_int(dec, max_frac);
    let mut digits: i128 = 0;
    for digit in &dec.digits {
        let Some(next) = digits
            .checked_mul(10)
            .and_then(|value| value.checked_add(i128::from(*digit)))
        else {
            return;
        };
        digits = next;
    }
    let k = dec.point - dec.digits.len() as i32 + max_frac as i32;
    let inc = i128::from(increment);
    let (numerator, denominator) = if k >= 0 {
        let Some(pow) = 10i128.checked_pow(k as u32) else {
            return;
        };
        let Some(numerator) = digits.checked_mul(pow) else {
            return;
        };
        (numerator, inc)
    } else if k >= -38 {
        let Some(pow) = 10i128.checked_pow((-k) as u32) else {
            return;
        };
        let Some(denominator) = inc.checked_mul(pow) else {
            return;
        };
        (digits, denominator)
    } else {
        return;
    };
    let mut quotient = numerator / denominator;
    let remainder = numerator % denominator;
    if remainder == 0 {
        let Some(scaled) = quotient.checked_mul(inc) else {
            return;
        };
        if let Some(parsed) = parse_decimal_text(&format!("{scaled}e-{max_frac}")) {
            *dec = parsed;
        }
        return;
    }
    let double = remainder * 2;
    let round_up = match mode {
        "ceil" => !negative,
        "floor" => negative,
        "expand" => true,
        "trunc" => false,
        "halfTrunc" => double > denominator,
        "halfEven" => double > denominator || (double == denominator && quotient % 2 != 0),
        "halfCeil" => double > denominator || (double == denominator && !negative),
        "halfFloor" => double > denominator || (double == denominator && negative),
        _ => double >= denominator,
    };
    if round_up {
        quotient += 1;
    }
    let Some(scaled) = quotient.checked_mul(inc) else {
        return;
    };
    if let Some(parsed) = parse_decimal_text(&format!("{scaled}e-{max_frac}")) {
        *dec = parsed;
    }
}
pub(super) fn decimal_to_f64(dec: &Decimal) -> f64 {
    let mut out = 0.0;
    for (index, digit) in dec.digits.iter().enumerate() {
        out += f64::from(*digit) * 10f64.powi(dec.point - 1 - index as i32);
    }
    out
}
