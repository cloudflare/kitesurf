// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript RegExp pattern decoding into code points for regress.

use crate::error::{ErrorKind, JsError};
use crate::parser::RegExpFlags;

use super::{hex_value, is_high_surrogate, is_low_surrogate};

fn invalid_escape() -> JsError {
    JsError::new(
        ErrorKind::SyntaxError,
        "Invalid regular expression: Invalid unicode escape",
    )
}

fn push_hex4(out: &mut Vec<u32>, value: u16) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(u32::from(b'\\'));
    out.push(u32::from(b'u'));
    for shift in (0..4u32).rev() {
        let nibble = ((u32::from(value) >> (shift * 4)) & 0xF) as usize;
        out.push(u32::from(HEX[nibble]));
    }
}

fn push_braced_escape(out: &mut Vec<u32>, digits: &[u16]) {
    let mut start = 0usize;
    while start + 1 < digits.len() && digits[start] == u16::from(b'0') {
        start += 1;
    }
    out.extend_from_slice(&[u32::from(b'\\'), u32::from(b'u'), u32::from(b'{')]);
    for &digit in &digits[start..] {
        out.push(u32::from(digit));
    }
    out.push(u32::from(b'}'));
}

fn push_scalar_escape(out: &mut Vec<u32>, value: u32) {
    let text = format!("{value:x}");
    out.extend_from_slice(&[u32::from(b'\\'), u32::from(b'u'), u32::from(b'{')]);
    out.extend(text.bytes().map(u32::from));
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
        let mut value = 0u32;
        let mut overflow = false;
        while let Some(&unit) = units.get(end) {
            if unit == u16::from(b'}') {
                if end == start {
                    return Err(invalid_escape());
                }
                if overflow || value > 0x10_FFFF {
                    return Err(invalid_escape());
                }
                if (0xD800..=0xDFFF).contains(&value) {
                    out.push(value);
                } else {
                    push_braced_escape(&mut out, &units[start..end]);
                }
                return Ok((out, end + 1));
            }
            let Some(digit) = hex_value(unit) else {
                return Err(invalid_escape());
            };
            value = value.saturating_mul(16).saturating_add(digit);
            if value > 0x10_FFFF {
                overflow = true;
            }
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

fn decode_unicode(units: &[u16]) -> Result<Vec<u32>, JsError> {
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0usize;
    while index < units.len() {
        let unit = units[index];
        if unit == u16::from(b'\\') {
            let Some(&next) = units.get(index + 1) else {
                out.push(u32::from(unit));
                index += 1;
                continue;
            };
            if next == u16::from(b'u') {
                let (emitted, next_index) = decode_unicode_escape(units, index)?;
                out.extend(emitted);
                index = next_index;
                continue;
            }
            out.push(u32::from(b'\\'));
            out.push(u32::from(next));
            index += 2;
            continue;
        }
        if is_high_surrogate(unit)
            && let Some(&low) = units.get(index + 1)
            && is_low_surrogate(low)
        {
            let scalar = 0x1_0000 + (u32::from(unit - 0xD800) << 10) + u32::from(low - 0xDC00);
            out.push(scalar);
            index += 2;
            continue;
        }
        out.push(u32::from(unit));
        index += 1;
    }
    Ok(out)
}

fn copy_group_name(units: &[u16], mut index: usize, out: &mut Vec<u32>) -> usize {
    while index < units.len() {
        let unit = units[index];
        if unit == u16::from(b'>') {
            out.push(u32::from(unit));
            return index + 1;
        }
        if unit == u16::from(b'\\') {
            out.push(u32::from(unit));
            index += 1;
            if let Some(&next) = units.get(index) {
                out.push(u32::from(next));
                index += 1;
            }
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

fn is_group_open(units: &[u16], index: usize) -> bool {
    units.get(index) == Some(&u16::from(b'('))
        && units.get(index + 1) == Some(&u16::from(b'?'))
        && units.get(index + 2) == Some(&u16::from(b'<'))
        && !matches!(
            units.get(index + 3),
            Some(&u) if u == u16::from(b'=') || u == u16::from(b'!')
        )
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

fn decode_non_unicode(units: &[u16]) -> Vec<u32> {
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0usize;
    let mut in_class = false;
    while index < units.len() {
        let unit = units[index];
        if unit == u16::from(b'\\') {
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
            out.push(u32::from(unit));
            index += 1;
            if let Some(&next) = units.get(index) {
                out.push(u32::from(next));
                index += 1;
            }
            continue;
        }
        if !in_class && is_group_open(units, index) {
            out.extend_from_slice(&[u32::from(b'('), u32::from(b'?'), u32::from(b'<')]);
            index = copy_group_name(units, index + 3, &mut out);
            continue;
        }
        if unit == u16::from(b'[') {
            in_class = true;
        } else if unit == u16::from(b']') {
            in_class = false;
        }
        out.push(u32::from(unit));
        index += 1;
    }
    out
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
        let tail = &decoded[index..];
        if tail.starts_with(&[open, caret, slash, non_word, close]) {
            out.extend_from_slice(&[slash, word]);
            index += 5;
            continue;
        }
        if tail.starts_with(&[open, caret, slash, word, close]) {
            out.extend_from_slice(&[slash, non_word]);
            index += 5;
            continue;
        }
        if tail.starts_with(&[open, slash, non_word, close]) {
            out.extend_from_slice(&[slash, non_word]);
            index += 4;
            continue;
        }
        if tail.starts_with(&[open, slash, word, close]) {
            out.extend_from_slice(&[slash, word]);
            index += 4;
            continue;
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
    let decoded = if unicode {
        decode_unicode(units)?
    } else {
        decode_non_unicode(units)
    };
    Ok(match (icase, unicode) {
        (true, true) => rewrite_icase_brackets(decoded),
        (true, false) => super::legacy_case::spell_out_classes(&decoded),
        (false, _) => decoded,
    })
}
