// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Numeric literal and RegExp literal scanning.

use smallvec::SmallVec;

use super::ident::is_ident_start_char;
use super::{is_line_terminator_char, Lexer, Token, TokenKind};
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::parser::ast::RegExpFlags;

#[derive(Clone, Copy)]
struct RadixBits {
    sig: u64,
    bits: u32,
    dropped: u64,
    sticky: bool,
    started: bool,
}

impl RadixBits {
    fn new() -> Self {
        Self {
            sig: 0,
            bits: 0,
            dropped: 0,
            sticky: false,
            started: false,
        }
    }

    fn push_bit(&mut self, bit: u8) {
        if !self.started {
            if bit == 0 {
                return;
            }
            self.started = true;
        }
        if self.bits < 64 {
            self.sig = (self.sig << 1) | u64::from(bit);
            self.bits += 1;
        } else {
            self.dropped += 1;
            self.sticky |= bit != 0;
        }
    }

    fn feed(&mut self, digit: u32, width: u32) {
        for shift in (0..width).rev() {
            self.push_bit(((digit >> shift) & 1) as u8);
        }
    }

    fn finish(self) -> f64 {
        if !self.started {
            return 0.0;
        }
        if self.bits <= 53 {
            let exp = self.dropped as i64;
            return ldexp(self.sig as f64, exp);
        }
        let shift = self.bits - 53;
        let mask = (1u64 << shift) - 1;
        let mut mantissa = self.sig >> shift;
        let rem = self.sig & mask;
        let half = 1u64 << (shift - 1);
        let round_up = rem > half || (rem == half && (self.sticky || (mantissa & 1) == 1));
        let mut exp = i64::from(shift) + self.dropped as i64;
        if round_up {
            mantissa += 1;
            if mantissa >> 53 != 0 {
                mantissa >>= 1;
                exp += 1;
            }
        }
        ldexp(mantissa as f64, exp)
    }
}

fn ldexp(value: f64, exp: i64) -> f64 {
    if exp > 1100 {
        return f64::INFINITY;
    }
    if exp < -1100 {
        return 0.0;
    }
    value * 2f64.powi(exp as i32)
}

#[inline]
fn digit_value(b: u8, radix: u32) -> Option<u32> {
    let v = match b {
        b'0'..=b'9' => u32::from(b - b'0'),
        b'a'..=b'f' => u32::from(b - b'a' + 10),
        b'A'..=b'F' => u32::from(b - b'A' + 10),
        _ => return None,
    };
    (v < radix).then_some(v)
}

/// Lexes a numeric, BigInt, or legacy octal literal starting at `start`.
pub(super) fn lex_number(lexer: &mut Lexer, start: usize) -> Result<TokenKind, JsError> {
    let bytes = lexer.bytes;
    if bytes[start] == b'0'
        && let Some(&next) = bytes.get(start + 1)
    {
        if matches!(next, b'x' | b'X' | b'b' | b'B' | b'o' | b'O') {
            return lex_radix(lexer, start, next);
        }
        if next.is_ascii_digit() {
            return lex_leading_zero(lexer, start);
        }
        if next == b'_' {
            return Err(JsError::syntax(
                "Numeric separator is not allowed after leading zero",
                Span::new(start as u32, start as u32 + 2),
            ));
        }
    }
    let end = lex_decimal(lexer, start)?;
    let mut is_bigint = false;
    let mut scan_end = end;
    if bytes.get(scan_end) == Some(&b'n')
        && !bytes[start..scan_end].contains(&b'.')
        && !bytes[start..scan_end]
            .iter()
            .any(|b| matches!(b, b'e' | b'E'))
    {
        is_bigint = true;
        scan_end += 1;
    }
    check_numeric_follow(lexer.source, scan_end, start)?;
    lexer.pos = scan_end as u32;
    if is_bigint {
        return Ok(TokenKind::BigInt);
    }
    let value = parse_decimal_slice(&bytes[start..end], start)?;
    Ok(TokenKind::Number {
        value,
        legacy_octal: false,
    })
}

fn parse_decimal_slice(slice: &[u8], start: usize) -> Result<f64, JsError> {
    if !slice.is_empty() && slice.len() <= 15 && slice.iter().all(u8::is_ascii_digit) {
        let mut value: u64 = 0;
        for &b in slice {
            value = value * 10 + u64::from(b - b'0');
        }
        return Ok(value as f64);
    }
    let mut clean: SmallVec<[u8; 64]> = SmallVec::new();
    for &b in slice {
        if b != b'_' {
            clean.push(b);
        }
    }
    if clean.first() == Some(&b'.') {
        clean.insert(0, b'0');
    }
    if let Some(dot) = clean.iter().position(|b| *b == b'.')
        && !clean.get(dot + 1).is_some_and(u8::is_ascii_digit)
    {
        clean.insert(dot + 1, b'0');
    }
    let text = std::str::from_utf8(&clean).map_err(|_| {
        JsError::syntax(
            "Invalid or unexpected token",
            Span::new(start as u32, (start + slice.len()) as u32),
        )
    })?;
    fast_float2::parse::<f64, _>(text).map_err(|_| {
        JsError::syntax(
            "Invalid or unexpected token",
            Span::new(start as u32, (start + slice.len()) as u32),
        )
    })
}

fn lex_decimal(lexer: &mut Lexer, start: usize) -> Result<usize, JsError> {
    let bytes = lexer.bytes;
    let mut i = start;
    let mut has_int_digits = false;
    if bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i = scan_decimal_digits(bytes, i, start)?;
        has_int_digits = true;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        if bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i = scan_decimal_digits(bytes, i, start)?;
        } else if !has_int_digits {
            return Err(JsError::syntax(
                "Invalid or unexpected token",
                Span::new(start as u32, i as u32),
            ));
        }
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
            return Err(JsError::syntax(
                "Invalid exponent",
                Span::new(start as u32, i as u32),
            ));
        }
        i = scan_decimal_digits(bytes, i, start)?;
    }
    Ok(i)
}

fn scan_decimal_digits(bytes: &[u8], mut i: usize, start: usize) -> Result<usize, JsError> {
    let mut seen = false;
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_digit() {
            seen = true;
            i += 1;
            continue;
        }
        if b == b'_' {
            if !seen || !bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                return Err(JsError::syntax(
                    "Invalid numeric separator",
                    Span::new(start as u32, (i + 1) as u32),
                ));
            }
            i += 1;
            continue;
        }
        break;
    }
    if !seen {
        return Err(JsError::syntax(
            "Invalid or unexpected token",
            Span::new(start as u32, i as u32),
        ));
    }
    Ok(i)
}

fn lex_leading_zero(lexer: &mut Lexer, start: usize) -> Result<TokenKind, JsError> {
    let bytes = lexer.bytes;
    let mut i = start;
    while bytes
        .get(i)
        .is_some_and(|b| b.is_ascii_digit() || *b == b'_')
    {
        if bytes[i] == b'_' {
            return Err(JsError::syntax(
                "Numeric separator is not allowed in legacy literals",
                Span::new(start as u32, (i + 1) as u32),
            ));
        }
        i += 1;
    }
    let octal = bytes[start..i].iter().all(|b| (b'0'..=b'7').contains(b));
    if !octal {
        // An 8 or a 9 makes the literal decimal, so it can have a fraction and an exponent.
        // Behind an octal one, a dot starts a property access.
        i = lex_decimal(lexer, start)?;
    }
    if bytes.get(i) == Some(&b'n') {
        return Err(JsError::syntax(
            "Invalid or unexpected token",
            Span::new(start as u32, (i + 1) as u32),
        ));
    }
    check_numeric_follow(lexer.source, i, start)?;
    lexer.pos = i as u32;
    let digits = &bytes[start..i];
    if octal {
        let mut bits = RadixBits::new();
        for &b in digits {
            bits.feed(u32::from(b - b'0'), 3);
        }
        return Ok(TokenKind::Number {
            value: bits.finish(),
            legacy_octal: true,
        });
    }
    let value = parse_decimal_slice(digits, start)?;
    Ok(TokenKind::Number {
        value,
        legacy_octal: true,
    })
}

fn lex_radix(lexer: &mut Lexer, start: usize, prefix: u8) -> Result<TokenKind, JsError> {
    let bytes = lexer.bytes;
    let (radix, width) = match prefix {
        b'x' | b'X' => (16u32, 4u32),
        b'b' | b'B' => (2, 1),
        _ => (8, 3),
    };
    let mut i = start + 2;
    let mut seen = false;
    let mut bits = RadixBits::new();
    let mut last_was_digit = false;
    while let Some(&b) = bytes.get(i) {
        if let Some(d) = digit_value(b, radix) {
            bits.feed(d, width);
            seen = true;
            last_was_digit = true;
            i += 1;
            continue;
        }
        if b == b'_' {
            let next_ok = bytes
                .get(i + 1)
                .and_then(|c| digit_value(*c, radix))
                .is_some();
            if !last_was_digit || !next_ok {
                return Err(JsError::syntax(
                    "Invalid numeric separator",
                    Span::new(start as u32, (i + 1) as u32),
                ));
            }
            last_was_digit = false;
            i += 1;
            continue;
        }
        break;
    }
    if !seen {
        return Err(JsError::syntax(
            "Invalid or unexpected token",
            Span::new(start as u32, i as u32),
        ));
    }
    let is_bigint = bytes.get(i) == Some(&b'n');
    if is_bigint {
        i += 1;
    }
    check_numeric_follow(lexer.source, i, start)?;
    lexer.pos = i as u32;
    if is_bigint {
        return Ok(TokenKind::BigInt);
    }
    Ok(TokenKind::Number {
        value: bits.finish(),
        legacy_octal: false,
    })
}

fn check_numeric_follow(source: &str, end: usize, start: usize) -> Result<(), JsError> {
    let bytes = source.as_bytes();
    let Some(&b) = bytes.get(end) else {
        return Ok(());
    };
    let ident_start = if b >= 0x80 {
        let ch = source[end..].chars().next().unwrap_or('\0');
        is_ident_start_char(ch)
    } else {
        b == b'\\' || b == b'$' || b == b'_' || b.is_ascii_alphabetic()
    };
    if !ident_start {
        return Ok(());
    }
    Err(JsError::syntax(
        "Identifier directly after number",
        Span::new(start as u32, (end + 1) as u32),
    ))
}

/// Lexes a RegExp literal starting at the current `/` position.
pub(super) fn lex_regexp(lexer: &mut Lexer) -> Result<Token, JsError> {
    let bytes = lexer.bytes;
    let source = lexer.source;
    let start = lexer.pos as usize;
    let mut i = start + 1;
    let mut in_class = false;
    let body_end;
    loop {
        let Some(&b) = bytes.get(i) else {
            return Err(JsError::syntax(
                "Invalid regular expression: missing /",
                Span::new(start as u32, bytes.len() as u32),
            ));
        };
        match b {
            b'\\' => {
                i += 1;
                let Some(&esc) = bytes.get(i) else {
                    return Err(JsError::syntax(
                        "Invalid regular expression: missing /",
                        Span::new(start as u32, bytes.len() as u32),
                    ));
                };
                if esc >= 0x80 {
                    let ch = source[i..].chars().next().unwrap_or('\0');
                    if is_line_terminator_char(ch) {
                        return Err(JsError::syntax(
                            "Line terminator not allowed in regular expression literal",
                            Span::new(i as u32, (i + ch.len_utf8()) as u32),
                        ));
                    }
                    i += ch.len_utf8();
                } else {
                    if esc == b'\n' || esc == b'\r' {
                        return Err(JsError::syntax(
                            "Line terminator not allowed in regular expression literal",
                            Span::new(i as u32, i as u32 + 1),
                        ));
                    }
                    i += 1;
                }
            }
            b'\n' | b'\r' => {
                return Err(JsError::syntax(
                    "Line terminator not allowed in regular expression literal",
                    Span::new(i as u32, i as u32 + 1),
                ));
            }
            b'[' => {
                in_class = true;
                i += 1;
            }
            b']' => {
                in_class = false;
                i += 1;
            }
            b'/' if !in_class => {
                body_end = i;
                i += 1;
                break;
            }
            b if b >= 0x80 => {
                let ch = source[i..].chars().next().unwrap_or('\0');
                if is_line_terminator_char(ch) {
                    return Err(JsError::syntax(
                        "Line terminator not allowed in regular expression literal",
                        Span::new(i as u32, (i + ch.len_utf8()) as u32),
                    ));
                }
                i += ch.len_utf8();
            }
            _ => i += 1,
        }
    }
    let flags_start = i;
    while bytes
        .get(i)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'$')
    {
        i += 1;
    }
    let flags = parse_regexp_flags(&bytes[flags_start..i], flags_start)?;
    lexer.pos = i as u32;
    Ok(Token {
        kind: TokenKind::RegExp {
            flags,
            pattern_end: body_end as u32,
        },
        span: Span::new(start as u32, i as u32),
        line_terminator_before: false,
    })
}

fn parse_regexp_flags(flags: &[u8], offset: usize) -> Result<RegExpFlags, JsError> {
    let mut bits = 0u16;
    for (idx, &b) in flags.iter().enumerate() {
        let bit = match b {
            b'd' => RegExpFlags::HAS_INDICES,
            b'g' => RegExpFlags::GLOBAL,
            b'i' => RegExpFlags::IGNORE_CASE,
            b'm' => RegExpFlags::MULTILINE,
            b's' => RegExpFlags::DOT_ALL,
            b'u' => RegExpFlags::UNICODE,
            b'v' => RegExpFlags::UNICODE_SETS,
            b'y' => RegExpFlags::STICKY,
            _ => {
                return Err(JsError::syntax(
                    "Invalid regular expression flags",
                    Span::new((offset + idx) as u32, (offset + idx + 1) as u32),
                ));
            }
        };
        if bits & bit != 0 {
            return Err(JsError::syntax(
                "Invalid regular expression flags",
                Span::new((offset + idx) as u32, (offset + idx + 1) as u32),
            ));
        }
        bits |= bit;
    }
    if bits & RegExpFlags::UNICODE != 0 && bits & RegExpFlags::UNICODE_SETS != 0 {
        return Err(JsError::syntax(
            "Invalid regular expression flags",
            Span::new(offset as u32, (offset + flags.len()) as u32),
        ));
    }
    Ok(RegExpFlags(bits))
}
