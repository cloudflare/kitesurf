// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Numeric literal and RegExp literal scanning.

use smallvec::SmallVec;

use super::ident::{hex_val, is_ascii_ident_start, is_ident_start_char};
use super::swar::ascii_ident_continue_len;
use super::syntax_at;
use super::{is_line_terminator_char, Lexer, Token, TokenKind};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::RegExpFlags;

#[derive(Clone, Copy, Default)]
struct RadixBits {
    sig: u64,
    bits: u32,
    dropped: u64,
    sticky: bool,
    started: bool,
}

impl RadixBits {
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
            return ldexp(self.sig as f64, self.dropped as i64);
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
    let v = u32::from(hex_val(b)?);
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
            return Err(syntax_at(
                "Numeric separator is not allowed after leading zero",
                start,
                start + 2,
            ));
        }
    }
    if let Some((end, value)) = scan_plain_integer(bytes, start) {
        check_numeric_follow(lexer.source, end, start)?;
        lexer.pos = end as u32;
        return Ok(TokenKind::Number {
            value: value as f64,
            legacy_octal: false,
        });
    }
    lex_number_generic(lexer, start)
}

/// Scans 1..=19 ASCII digits and returns the end offset and exact value, or
/// `None` when the literal continues with `.`, `e`/`E`, `_`, `n`, or a 20th
/// digit. 19 digits fit in a `u64`, whose `as f64` rounds to nearest-even.
#[inline]
fn scan_plain_integer(bytes: &[u8], start: usize) -> Option<(usize, u64)> {
    let mut i = start;
    let mut value: u64 = 0;
    while i < start + 19
        && let Some(&b) = bytes.get(i)
        && let d @ 0..=9 = b.wrapping_sub(b'0')
    {
        value = value * 10 + u64::from(d);
        i += 1;
    }
    if i == start {
        return None;
    }
    if let Some(&b) = bytes.get(i)
        && (b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'_' | b'n'))
    {
        return None;
    }
    Some((i, value))
}

/// Floats, exponents, separators, BigInts, 20+ digit integers, and errors.
#[cold]
#[inline(never)]
#[optimize(size)]
fn lex_number_generic(lexer: &mut Lexer, start: usize) -> Result<TokenKind, JsError> {
    let bytes = lexer.bytes;
    let end = lex_decimal(bytes, start)?;
    let is_bigint = bytes.get(end) == Some(&b'n')
        && !bytes[start..end]
            .iter()
            .any(|b| matches!(b, b'.' | b'e' | b'E'));
    let scan_end = end + usize::from(is_bigint);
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

const POW10: [u64; 10] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
];

fn parse_decimal_slice(slice: &[u8], start: usize) -> Result<f64, JsError> {
    let mut value: u64 = 0;
    let mut digits: u32 = 0;
    let mut i = 0;
    while i < slice.len() && digits < 15 {
        let d = slice[i].wrapping_sub(b'0');
        if d >= 10 {
            break;
        }
        value = value * 10 + u64::from(d);
        digits += 1;
        i += 1;
    }
    if i == slice.len() && digits > 0 {
        return Ok(value as f64);
    }
    if slice.get(i) == Some(&b'.') && digits > 0 {
        let mut j = i + 1;
        let mut frac: u64 = 0;
        let mut frac_digits: u32 = 0;
        while j < slice.len() && digits + frac_digits < 15 {
            let d = slice[j].wrapping_sub(b'0');
            if d >= 10 {
                break;
            }
            frac = frac * 10 + u64::from(d);
            frac_digits += 1;
            j += 1;
        }
        if j == slice.len() && (1..=9).contains(&frac_digits) {
            let scale = POW10[frac_digits as usize];
            // Exact integers below 2^53, so IEEE-754 division is correctly rounded.
            return Ok((value * scale + frac) as f64 / scale as f64);
        }
    }
    parse_decimal_slow(slice, start)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn parse_decimal_slow(slice: &[u8], start: usize) -> Result<f64, JsError> {
    let err = || syntax_at("Invalid or unexpected token", start, start + slice.len());
    if !slice.contains(&b'_') && slice.first() != Some(&b'.') && !slice.ends_with(b".") {
        let text = std::str::from_utf8(slice).map_err(|_| err())?;
        return text.parse::<f64>().map_err(|_| err());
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
    let text = std::str::from_utf8(&clean).map_err(|_| err())?;
    text.parse::<f64>().map_err(|_| err())
}

fn lex_decimal(bytes: &[u8], start: usize) -> Result<usize, JsError> {
    let mut i = start;
    if bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i = scan_decimal_digits(bytes, i, start)?;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        if bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i = scan_decimal_digits(bytes, i, start)?;
        }
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
            return Err(syntax_at("Invalid exponent", start, i));
        }
        i = scan_decimal_digits(bytes, i, start)?;
    }
    Ok(i)
}

fn scan_decimal_digits(bytes: &[u8], mut i: usize, start: usize) -> Result<usize, JsError> {
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_digit() {
            i += 1;
            continue;
        }
        if b == b'_' {
            if !bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                return Err(syntax_at("Invalid numeric separator", start, i + 1));
            }
            i += 1;
            continue;
        }
        break;
    }
    Ok(i)
}

#[optimize(size)]
fn lex_leading_zero(lexer: &mut Lexer, start: usize) -> Result<TokenKind, JsError> {
    let bytes = lexer.bytes;
    let mut i = start;
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_digit() {
            i += 1;
        } else if b == b'_' {
            return Err(syntax_at(
                "Numeric separator is not allowed in legacy literals",
                start,
                i + 1,
            ));
        } else {
            break;
        }
    }
    let octal = bytes[start..i].iter().all(|&b| b <= b'7');
    if !octal {
        // An 8 or a 9 makes the literal decimal, so it can have a fraction and an exponent.
        // Behind an octal one, a dot starts a property access.
        i = lex_decimal(bytes, start)?;
    }
    if bytes.get(i) == Some(&b'n') {
        return Err(syntax_at("Invalid or unexpected token", start, i + 1));
    }
    check_numeric_follow(lexer.source, i, start)?;
    lexer.pos = i as u32;
    let digits = &bytes[start..i];
    if octal {
        let mut bits = RadixBits::default();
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

#[optimize(size)]
fn lex_radix(lexer: &mut Lexer, start: usize, prefix: u8) -> Result<TokenKind, JsError> {
    let bytes = lexer.bytes;
    let (radix, width) = match prefix {
        b'x' | b'X' => (16u32, 4u32),
        b'b' | b'B' => (2, 1),
        _ => (8, 3),
    };
    let mut i = start + 2;
    let mut seen = false;
    let mut bits = RadixBits::default();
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
                return Err(syntax_at("Invalid numeric separator", start, i + 1));
            }
            last_was_digit = false;
            i += 1;
            continue;
        }
        break;
    }
    if !seen {
        return Err(syntax_at("Invalid or unexpected token", start, i));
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

#[inline]
fn check_numeric_follow(source: &str, end: usize, start: usize) -> Result<(), JsError> {
    let Some(&b) = source.as_bytes().get(end) else {
        return Ok(());
    };
    if b < 0x80 && b != b'\\' && !is_ascii_ident_start(b) {
        return Ok(());
    }
    reject_numeric_follow(source, end, start)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn reject_numeric_follow(source: &str, end: usize, start: usize) -> Result<(), JsError> {
    let b = source.as_bytes()[end];
    let ident_start = if b >= 0x80 {
        let ch = source[end..].chars().next().unwrap_or('\0');
        is_ident_start_char(ch)
    } else {
        b == b'\\' || is_ascii_ident_start(b)
    };
    if !ident_start {
        return Ok(());
    }
    Err(syntax_at(
        "Identifier directly after number",
        start,
        end + 1,
    ))
}

#[optimize(size)]
fn line_term_error(pos: usize, width: usize) -> JsError {
    syntax_at(
        "Line terminator not allowed in regular expression literal",
        pos,
        pos + width,
    )
}

fn regexp_char_len(source: &str, pos: usize) -> Result<usize, JsError> {
    let ch = source[pos..].chars().next().unwrap_or('\0');
    if is_line_terminator_char(ch) {
        return Err(line_term_error(pos, ch.len_utf8()));
    }
    Ok(ch.len_utf8())
}

#[optimize(size)]
fn regexp_flags_error(start: usize, end: usize) -> JsError {
    syntax_at("Invalid regular expression flags", start, end)
}

/// Lexes a RegExp literal starting at the current `/` position.
#[optimize(size)]
pub(super) fn lex_regexp(lexer: &mut Lexer) -> Result<Token, JsError> {
    let bytes = lexer.bytes;
    let source = lexer.source;
    let start = lexer.pos as usize;
    let mut i = start + 1;
    let mut in_class = false;
    let body_end;
    loop {
        let Some(&first) = bytes.get(i) else {
            return Err(syntax_at(
                "Invalid regular expression: missing /",
                start,
                bytes.len(),
            ));
        };
        let escaped = first == b'\\';
        let b = if escaped {
            i += 1;
            let Some(&esc) = bytes.get(i) else {
                return Err(syntax_at(
                    "Invalid regular expression: missing /",
                    start,
                    bytes.len(),
                ));
            };
            esc
        } else {
            first
        };
        if b == b'\n' || b == b'\r' {
            return Err(line_term_error(i, 1));
        }
        if b >= 0x80 {
            i += regexp_char_len(source, i)?;
            continue;
        }
        if !escaped {
            match b {
                b'[' => in_class = true,
                b']' => in_class = false,
                b'/' if !in_class => {
                    body_end = i;
                    i += 1;
                    break;
                }
                _ => {}
            }
        }
        i += 1;
    }
    let flags_start = i;
    i += ascii_ident_continue_len(&bytes[i..]);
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

#[optimize(size)]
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
            _ => 0,
        };
        if bit == 0 || bits & bit != 0 {
            return Err(regexp_flags_error(offset + idx, offset + idx + 1));
        }
        bits |= bit;
    }
    if bits & RegExpFlags::UNICODE != 0 && bits & RegExpFlags::UNICODE_SETS != 0 {
        return Err(regexp_flags_error(offset, offset + flags.len()));
    }
    Ok(RegExpFlags(bits))
}
