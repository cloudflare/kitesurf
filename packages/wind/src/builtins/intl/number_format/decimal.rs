// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0




const MAX_POINT: i64 = 1_000_000_000_000_000;
const MIN_POINT: i64 = -323;
// V8 15.9 and ICU report an ICU error outside these decimal exponents.
const ICU_MIN_POINT: i64 = -999_999_999;
const ICU_ZERO_MAX_SCALE: i64 = 999_999_999;
const ICU_ZERO_MIN_SCALE: i64 = -1_000_000_032;

#[derive(Clone, Debug)]
pub(in crate::builtins::intl) struct Decimal {
    pub(crate) digits: SmallVec<[u8; 32]>,
    pub(crate) point: i64,
}
            point: text.len() as i64,
fn parse_exponent(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let (negative, digits) = match bytes.first() {
        Some(b'+') => (false, &bytes[1..]),
        Some(b'-') => (true, &bytes[1..]),
        _ => (false, bytes),
    };
    if digits.is_empty() || !digits.iter().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut value = 0i64;
    for &byte in digits {
        value = value
            .saturating_mul(10)
            .saturating_add(i64::from(byte - b'0'))
            .min(MAX_POINT);
    }
    Some(if negative { -value } else { value })
}

fn zero_exponent_out_of_range(text: &str) -> bool {
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(pos) => (&text[..pos], parse_exponent(&text[pos + 1..]).unwrap_or(0)),
        None => (text, 0),
    };
    let fraction = mantissa
        .split_once('.')
        .map_or(0, |(_, after)| after.len() as i64);
    let scale = exponent.saturating_sub(fraction);
    !(ICU_ZERO_MIN_SCALE..=ICU_ZERO_MAX_SCALE).contains(&scale)
}

pub(super) fn icu_exponent_error(dec: &Decimal, text: &str) -> bool {
    if dec.is_zero() {
        return zero_exponent_out_of_range(text);
    }
    dec.point <= ICU_MIN_POINT
}

    let text = text.trim();
    let rest = text
        .strip_prefix('-')
        .or_else(|| text.strip_prefix('+'))
        .unwrap_or(text);
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(pos) => (&rest[..pos], parse_exponent(&rest[pos + 1..])?),
        None => (rest, 0),
    };
    let mut point = None;
    for ch in mantissa.chars() {
        if ch == '.' {
            if point.is_some() {
                return None;
            }
            point = Some(digits.len() as i64);
        } else if ch.is_ascii_digit() {
            digits.push(ch as u8 - b'0');
        } else {
            return None;
        }
    }
    let mut point = point
        .unwrap_or(digits.len() as i64)
        .saturating_add(exponent);
    let first = digits.iter().position(|&d| d != 0).unwrap_or(digits.len());
    if first == digits.len() {
    }
    digits.drain(..first);
    point = point
        .saturating_sub(first as i64)
        .clamp(-MAX_POINT, MAX_POINT);
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
    }
    Some(Decimal { digits, point })
}
fn round_decimal(dec: &mut Decimal, keep: i64, mode: &str, positive: bool) {
        return;
    }
    let len = dec.digits.len() as i64;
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
            dec.point = new_point;
        } else {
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
    };
        }
    }
type Text = SmallVec<[u8; 32]>;
    pub(crate) magnitude: i64,
        if dec.is_zero() || dec.point < MIN_POINT {
            dec = Decimal::zero();
        }
        }
        let len = dec.digits.len() as i64;
        }
        fraction.extend(zeros(i64::from(missing)));
        }
        let padding = zeros(i64::from(limits.min_int) - integer.len() as i64);
            magnitude: if is_zero { i64::MIN } else { dec.point - 1 },
        }
    }
}
pub(in crate::builtins::intl) fn zeros(count: i64) -> impl Iterator<Item = u8> {
    }
}
    let by_fraction = dec.point + i64::from(limits.max_frac);
    let by_digits = i64::from(limits.max_sig);
    } else {
        } else {
    }
}
    dec: &mut Decimal,
    increment: u32,
    max_frac: u32,
    negative: bool,
    mode: &str,
) {
    if max_frac > 18 {
        return;
    }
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
    let k = dec.point - dec.digits.len() as i64 + i64::from(max_frac);
    let inc = i128::from(increment);
    let (numerator, denominator) = if k >= 0 {
        let Ok(power) = u32::try_from(k) else {
            return;
        };
        if power > 38 {
            return;
        }
        let Some(pow) = 10i128.checked_pow(power) else {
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
    if dec.is_zero() {
        return 0.0;
    }
    let mut out = 0.0;
    for (index, digit) in dec.digits.iter().enumerate() {
        if *digit == 0 {
            continue;
        }
        let exponent = dec.point - 1 - index as i64;
        if exponent > 308 {
            return f64::INFINITY;
        }
        if exponent < -324 {
            continue;
        }
    }
    out
}
