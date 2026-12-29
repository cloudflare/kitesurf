// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript RegExp pattern decoding into code points for regress.

use alloc::vec::Vec;

use crate::error::{ErrorKind, JsError};
use crate::parser::RegExpFlags;

use super::{
    HIGH_SURROGATE_END, HIGH_SURROGATE_START, LOW_SURROGATE_END, LOW_SURROGATE_START, hex_value,
};

const HEX: &[u8; 16] = b"0123456789abcdef";
const MAX_DECODED_LENGTH: usize = 2_097_152;
const INITIAL_DECODE_CAPACITY: usize = 4096;

fn too_long() -> JsError {
    JsError::new(ErrorKind::SyntaxError, "Regular expression is too long")
}

fn invalid_escape() -> JsError {
    JsError::new(ErrorKind::SyntaxError, "Invalid unicode escape")
}

fn push_hex4(out: &mut Vec<u32>, value: u16) {
    out.push(u32::from(b'\\'));
    out.push(u32::from(b'u'));
    for shift in (0..4u32).rev() {
        let nibble = ((u32::from(value) >> (shift * 4)) & 0xF) as usize;
        out.push(u32::from(HEX[nibble]));
    }
}

fn push_scalar_escape(out: &mut Vec<u32>, value: u32) {
    let mut digits = [0u32; 8];
    let mut len = 0;
    let mut remaining = value;
    loop {
        digits[len] = u32::from(HEX[(remaining & 0xF) as usize]);
        len += 1;
        remaining >>= 4;
        if remaining == 0 {
            break;
        }
    }
    out.extend_from_slice(&[u32::from(b'\\'), u32::from(b'u'), u32::from(b'{')]);
    for &digit in digits[..len].iter().rev() {
        out.push(digit);
    }
    out.push(u32::from(b'}'));
}

fn try_hex4(units: &[u16], start: usize) -> Option<u16> {
    let mut value = 0u16;
    for offset in 0..4 {
        let digit = hex_value(*units.get(start + offset)?)? as u16;
        value = (value << 4) | digit;
    }
    Some(value)
}

fn decode_unicode_escape(units: &[u16], slash: usize) -> Result<(Vec<u32>, usize), JsError> {
    let mut out = Vec::new();
    let cursor = slash + 2;
    if units.get(cursor) == Some(&u16::from(b'{')) {
        let start = cursor + 1;
        let mut end = start;
        while units.get(end) == Some(&u16::from(b'0')) {
            end += 1;
        }
        let mut digits = end - start;
        let mut value = 0u32;
        while let Some(&unit) = units.get(end) {
            if unit == u16::from(b'}') {
                if digits == 0 || value > 0x10_FFFF {
                    return Err(invalid_escape());
                }
                if (0xD800..=0xDFFF).contains(&value) {
                    out.push(value);
                } else {
                    push_scalar_escape(&mut out, value);
                }
                return Ok((out, end + 1));
            }
            let Some(digit) = hex_value(unit) else {
                return Err(invalid_escape());
            };
            value = value.saturating_mul(16).saturating_add(digit);
            digits = digits.saturating_add(1);
            end += 1;
        }
        return Err(invalid_escape());
    }
    let Some(high) = try_hex4(units, cursor) else {
        return Err(invalid_escape());
    };
    let after = cursor + 4;
    if is_high_surrogate(high)
        && units.get(after) == Some(&u16::from(b'\\'))
        && units.get(after + 1) == Some(&u16::from(b'u'))
        && units.get(after + 2) != Some(&u16::from(b'{'))
        && let Some(low) = try_hex4(units, after + 2)
        && is_low_surrogate(low)
    {
        let scalar = 0x1_0000 + (u32::from(high - 0xD800) << 10) + u32::from(low - 0xDC00);
        push_scalar_escape(&mut out, scalar);
        return Ok((out, after + 6));
    }
    if is_high_surrogate(high) || is_low_surrogate(high) {
        out.push(u32::from(high));
    } else {
        push_hex4(&mut out, high);
    }
    Ok((out, after))
}

fn decode_units(units: &[u16], unicode: bool) -> Result<Vec<u32>, JsError> {
    let mut out = Vec::with_capacity(units.len().min(INITIAL_DECODE_CAPACITY));
    let mut index = 0usize;
    let mut in_class = false;
    while index < units.len() {
        if out.len() > MAX_DECODED_LENGTH {
            return Err(too_long());
        }
        let unit = units[index];
        if unit == u16::from(b'\\') {
            if unicode {
                if units.get(index + 1) == Some(&u16::from(b'u')) {
                    let (emitted, next_index) = decode_unicode_escape(units, index)?;
                    out.extend(emitted);
                    index = next_index;
                    continue;
                }
            } else {
                if !in_class
                    && units.get(index + 1) == Some(&u16::from(b'k'))
                    && units.get(index + 2) == Some(&u16::from(b'<'))
                {
                    out.extend_from_slice(&[u32::from(b'\\'), u32::from(b'k'), u32::from(b'<')]);
                    index = copy_group_name(units, index + 3, &mut out);
                    continue;
                }
                if units.get(index + 1) == Some(&u16::from(b'u')) {
                    index = push_non_unicode_escape(units, index, &mut out);
                    continue;
                }
            }
            index = copy_escape(units, index + 1, &mut out);
            continue;
        }
        if unicode {
            if is_high_surrogate(unit)
                && let Some(&low) = units.get(index + 1)
                && is_low_surrogate(low)
            {
                let scalar = 0x1_0000 + (u32::from(unit - 0xD800) << 10) + u32::from(low - 0xDC00);
                out.push(scalar);
                index += 2;
                continue;
            }
        } else if !in_class && super::is_named_group_open(units, index) {
            out.extend_from_slice(&[u32::from(b'('), u32::from(b'?'), u32::from(b'<')]);
            index = copy_group_name(units, index + 3, &mut out);
            continue;
        }
        if !unicode && unit == u16::from(b'[') {
            in_class = true;
        } else if !unicode && unit == u16::from(b']') {
            in_class = false;
        }
        out.push(u32::from(unit));
        index += 1;
    }
    if out.len() > MAX_DECODED_LENGTH {
        return Err(too_long());
    }
    Ok(out)
}

fn copy_escape(units: &[u16], index: usize, out: &mut Vec<u32>) -> usize {
    out.push(u32::from(b'\\'));
    match units.get(index) {
        Some(&next) => {
            out.push(u32::from(next));
            index + 1
        }
        None => index,
    }
}

fn copy_group_name(units: &[u16], mut index: usize, out: &mut Vec<u32>) -> usize {
    while index < units.len() {
        let unit = units[index];
        if unit == u16::from(b'>') {
            out.push(u32::from(unit));
            return index + 1;
        }
        if unit == u16::from(b'\\') {
            index = copy_escape(units, index + 1, out);
            continue;
        }
        if is_high_surrogate(unit)
            && let Some(&low) = units.get(index + 1)
            && is_low_surrogate(low)
        {
            push_hex4(out, unit);
            push_hex4(out, low);
            index += 2;
            continue;
        }
        out.push(u32::from(unit));
        index += 1;
    }
    index
}

fn push_non_unicode_escape(units: &[u16], index: usize, out: &mut Vec<u32>) -> usize {
    let Some(value) = try_hex4(units, index + 2) else {
        out.push(u32::from(b'u'));
        return index + 2;
    };
    if is_high_surrogate(value) || is_low_surrogate(value) {
        out.push(u32::from(value));
    } else {
        push_hex4(out, value);
    }
    index + 6
}

fn rewrite_icase_brackets(decoded: Vec<u32>) -> Vec<u32> {
    let slash = u32::from(b'\\');
    let open = u32::from(b'[');
    let close = u32::from(b']');
    let caret = u32::from(b'^');
    let word = u32::from(b'w');
    let non_word = u32::from(b'W');
    let mut out = Vec::with_capacity(decoded.len());
    let mut index = 0usize;
    let mut in_class = false;
    while index < decoded.len() {
        if decoded[index] == slash {
            out.push(slash);
            index += 1;
            if let Some(&next) = decoded.get(index) {
                out.push(next);
                index += 1;
            }
            continue;
        }
        let rest = &decoded[index..];
        if !in_class && rest.first() == Some(&open) {
            let negated = rest.get(1) == Some(&caret);
            let start = 1 + usize::from(negated);
            if let Some([backslash, c, bracket]) = rest.get(start..start + 3)
                && *backslash == slash
                && *bracket == close
                && (*c == word || *c == non_word)
            {
                out.push(slash);
                out.push(if negated { *c ^ 0x20 } else { *c });
                index += start + 3;
                continue;
            }
            in_class = true;
        } else if rest.first() == Some(&close) {
            in_class = false;
        }
        out.push(decoded[index]);
        index += 1;
    }
    out
}

/// Decodes ECMAScript pattern source into the code points regress parses.
pub(super) fn decode_pattern(units: &[u16], flags: RegExpFlags) -> Result<Vec<u32>, JsError> {
    let unicode = flags.0 & (RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS) != 0;
    let icase = flags.0 & RegExpFlags::IGNORE_CASE != 0;
    let decoded = decode_units(units, unicode)?;
    Ok(match (icase, unicode) {
        (true, true) => rewrite_icase_brackets(decoded),
        (true, false) => super::legacy_case::spell_out_classes(&decoded),
        (false, _) => decoded,
    })
}

pub(crate) fn is_high_surrogate(unit: u16) -> bool {
    (HIGH_SURROGATE_START..=HIGH_SURROGATE_END).contains(&unit)
}

pub(crate) fn is_low_surrogate(unit: u16) -> bool {
    (LOW_SURROGATE_START..=LOW_SURROGATE_END).contains(&unit)
}
