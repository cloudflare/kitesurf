// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! String and template literal scanning and WTF-16 decoding.

use memchr::{memchr, memchr2, memchr3};
use smallvec::SmallVec;

use super::ident::{hex_val, parse_unicode_escape_cp};
use super::swar::{swar_string_stop_len, swar_template_stop_len};
use super::syntax_at;
use super::{is_line_terminator_char, Lexer, Token, TokenKind};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{AstArena, StrId, TemplateQuasi};

const LONG_SCAN: usize = 32;

fn char_at(source: &str, pos: usize) -> char {
    source[pos..].chars().next().unwrap_or('\0')
}

fn push_char(out: &mut SmallVec<[u16; 32]>, ch: char, decode_surrogates: bool) {
    if decode_surrogates && let Some(unit) = crate::parser::surrogate_placeholder_unit(ch) {
        out.push(unit);
        return;
    }
    if ch.len_utf16() == 1 {
        out.push(ch as u32 as u16);
    } else {
        let mut buf = [0u16; 2];
        out.extend_from_slice(ch.encode_utf16(&mut buf));
    }
}

#[optimize(size)]
fn skip_escape(bytes: &[u8], source: &str, backslash: usize) -> Option<usize> {
    let next = backslash + 1;
    let b = *bytes.get(next)?;
    if b < 0x80 {
        if b == b'\r' {
            return Some(if bytes.get(next + 1) == Some(&b'\n') {
                next + 2
            } else {
                next + 1
            });
        }
        return Some(next + 1);
    }
    Some(next + char_at(source, next).len_utf8())
}

/// Lexes a single- or double-quoted string literal token. Raw U+2028/U+2029 are allowed.
pub(super) fn lex_string(lexer: &mut Lexer, start: usize) -> Result<TokenKind, JsError> {
    let quote = lexer.bytes()[start];
    let mut pos = start + 1;
    loop {
        let rest = &lexer.bytes()[pos..];
        let stop = if rest.len() < LONG_SCAN {
            swar_string_stop_len(rest, quote)
        } else {
            find_string_stop_long(rest, quote)
        };
        pos += stop;
        let Some(&b) = lexer.bytes().get(pos) else {
            return Err(syntax_at(
                "Invalid or unexpected token",
                start,
                lexer.bytes().len(),
            ));
        };
        if b == quote {
            lexer.pos = (pos + 1) as u32;
            return Ok(TokenKind::String);
        }
        if b == b'\\' {
            let Some(next) = skip_escape(lexer.bytes(), lexer.source, pos) else {
                return Err(syntax_at(
                    "Invalid or unexpected token",
                    start,
                    lexer.bytes().len(),
                ));
            };
            pos = next;
            continue;
        }
        if b == b'\n' || b == b'\r' {
            return Err(syntax_at("Invalid or unexpected token", pos, pos + 1));
        }
        let ch = char_at(lexer.source, pos);
        pos += ch.len_utf8();
    }
}

fn find_string_stop_long(rest: &[u8], quote: u8) -> usize {
    let idx = memchr2(quote, b'\\', rest).unwrap_or(rest.len());
    memchr2(b'\n', b'\r', &rest[..idx]).unwrap_or(idx)
}

#[derive(Clone, Copy)]
enum EscapeMode {
    String { strict: bool },
    Template,
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn hex_escape_error(slash: usize, end: usize) -> JsError {
    syntax_at("Invalid hexadecimal escape sequence", slash, end)
}

/// Decodes a string literal token span into a UTF-16 arena string.
pub(crate) fn decode_string(
    arena: &mut AstArena,
    source: &str,
    span: Span,
    strict: bool,
    decode_surrogates: bool,
) -> Result<StrId, JsError> {
    let start = span.start as usize;
    let end = span.end as usize;
    if end < start + 2 {
        return Err(JsError::syntax("Invalid string literal", span));
    }
    let raw = &source[start + 1..end - 1];
    let bytes = raw.as_bytes();
    // No escapes: unescaped ASCII points into the attached source, and only surrogate
    // placeholders need decode_units.
    if memchr(b'\\', bytes).is_none() && (!decode_surrogates || bytes.is_ascii()) {
        if bytes.is_ascii() {
            return Ok(arena
                .strings
                .push_source_ascii(source, start + 1, bytes.len()));
        }
        return Ok(arena.strings.push_str(raw));
    }
    let units = decode_units::<STRING_UNITS>(
        source.as_bytes(),
        source,
        start + 1,
        end - 1,
        strict,
        decode_surrogates,
    )?;
    Ok(arena.strings.push_utf16(&units))
}

const STRING_UNITS: u8 = 0;
const TEMPLATE_UNITS: u8 = 1;
const RAW_UNITS: u8 = 2;

fn push_line_break(out: &mut SmallVec<[u16; 32]>, bytes: &[u8], i: usize, end: usize) -> usize {
    out.push(0x000A);
    let next = i + 1;
    if next < end && bytes.get(next) == Some(&b'\n') {
        next + 1
    } else {
        next
    }
}

/// Appends an ASCII byte slice to `out` as UTF-16 code units, 16 bytes at a time.
fn push_ascii(out: &mut SmallVec<[u16; 32]>, bytes: &[u8]) {
    let mut chunks = bytes.chunks_exact(16);
    for chunk in &mut chunks {
        let mut units = [0u16; 16];
        for (unit, &byte) in units.iter_mut().zip(chunk) {
            *unit = u16::from(byte);
        }
        out.extend_from_slice(&units);
    }
    let tail = chunks.remainder();
    out.extend(tail.iter().map(|&byte| u16::from(byte)));
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn push_source_char(
    out: &mut SmallVec<[u16; 32]>,
    source: &str,
    i: usize,
    decode_surrogates: bool,
) -> usize {
    let ch = char_at(source, i);
    push_char(out, ch, decode_surrogates);
    i + ch.len_utf8()
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn push_mixed_chunk(
    out: &mut SmallVec<[u16; 32]>,
    source: &str,
    bytes: &[u8],
    mut i: usize,
    end: usize,
    decode_surrogates: bool,
) {
    while i < end {
        let b = bytes[i];
        if b >= 0x80 {
            i = push_source_char(out, source, i, decode_surrogates);
        } else {
            out.push(u16::from(b));
            i += 1;
        }
    }
}

fn decode_units<const MODE: u8>(
    bytes: &[u8],
    source: &str,
    start: usize,
    end: usize,
    strict: bool,
    decode_surrogates: bool,
) -> Result<SmallVec<[u16; 32]>, JsError> {
    let mut out: SmallVec<[u16; 32]> = SmallVec::new();
    out.reserve(end - start);
    let escape = if MODE == STRING_UNITS {
        EscapeMode::String { strict }
    } else {
        EscapeMode::Template
    };
    let mut i = start;
    while i < end {
        let rest = &bytes[i..end];
        let stop = match MODE {
            STRING_UNITS => memchr(b'\\', rest),
            TEMPLATE_UNITS => memchr2(b'\\', b'\r', rest),
            _ => memchr(b'\r', rest),
        }
        .unwrap_or(rest.len());
        let chunk = &rest[..stop];
        if !chunk.is_empty() {
            if chunk.is_ascii() {
                push_ascii(&mut out, chunk);
            } else {
                push_mixed_chunk(&mut out, source, bytes, i, i + stop, decode_surrogates);
            }
        }
        i += stop;
        if i >= end {
            break;
        }
        if MODE != RAW_UNITS && bytes[i] == b'\\' {
            i = decode_escape(bytes, source, i, end, escape, decode_surrogates, &mut out)?;
        } else {
            i = push_line_break(&mut out, bytes, i, end);
        }
    }
    Ok(out)
}

fn decode_escape(
    bytes: &[u8],
    source: &str,
    slash: usize,
    limit: usize,
    mode: EscapeMode,
    decode_surrogates: bool,
    out: &mut SmallVec<[u16; 32]>,
) -> Result<usize, JsError> {
    let i = slash + 1;
    let Some(&b) = bytes
        .get(i)
        .filter(|_| !matches!(mode, EscapeMode::Template) || i < limit)
    else {
        return Err(escape_missing_error(slash, limit, mode));
    };
    if b == b'\r' || b == b'\n' {
        return Ok(if b == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            i + 2
        } else {
            i + 1
        });
    }
    if b >= 0x80 {
        return Ok(decode_wide_escape(source, i, decode_surrogates, out));
    }
    match b {
        b'n' | b'r' | b't' | b'b' | b'f' | b'v' | b'\\' | b'\'' | b'"' | b'`' | b'$' => {
            out.push(match b {
                b'n' => 0x000A,
                b'r' => 0x000D,
                b't' => 0x0009,
                b'b' => 0x0008,
                b'f' => 0x000C,
                b'v' => 0x000B,
                _ => u16::from(b),
            });
            Ok(i + 1)
        }
        b'0'..=b'9' => decode_digit_escape(bytes, i, slash, mode, out),
        b'x' => decode_hex_escape(bytes, i, slash, out),
        b'u' => decode_unicode_escape(bytes, slash, out),
        _ => {
            out.push(u16::from(b));
            Ok(i + 1)
        }
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn escape_missing_error(slash: usize, limit: usize, mode: EscapeMode) -> JsError {
    let message = match mode {
        EscapeMode::Template => "Invalid escape sequence in template literal",
        EscapeMode::String { .. } => "Invalid or unexpected token",
    };
    syntax_at(message, slash, limit)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn decode_wide_escape(
    source: &str,
    i: usize,
    decode_surrogates: bool,
    out: &mut SmallVec<[u16; 32]>,
) -> usize {
    let ch = char_at(source, i);
    if !is_line_terminator_char(ch) {
        push_char(out, ch, decode_surrogates);
    }
    i + ch.len_utf8()
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn decode_hex_escape(
    bytes: &[u8],
    i: usize,
    slash: usize,
    out: &mut SmallVec<[u16; 32]>,
) -> Result<usize, JsError> {
    let Some(h1) = bytes.get(i + 1).and_then(|b| hex_val(*b)) else {
        return Err(hex_escape_error(slash, (i + 2).min(bytes.len())));
    };
    let Some(h2) = bytes.get(i + 2).and_then(|b| hex_val(*b)) else {
        return Err(hex_escape_error(slash, (i + 3).min(bytes.len())));
    };
    out.push(u16::from((h1 << 4) | h2));
    Ok(i + 3)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn decode_unicode_escape(
    bytes: &[u8],
    slash: usize,
    out: &mut SmallVec<[u16; 32]>,
) -> Result<usize, JsError> {
    let (cp, next) = parse_unicode_escape_cp(bytes, slash)?;
    if cp <= 0xFFFF {
        out.push(cp as u16);
    } else {
        let scaled = cp - 0x10000;
        out.push(0xD800 + ((scaled >> 10) as u16));
        out.push(0xDC00 + ((scaled & 0x3FF) as u16));
    }
    Ok(next)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn decode_digit_escape(
    bytes: &[u8],
    i: usize,
    slash: usize,
    mode: EscapeMode,
    out: &mut SmallVec<[u16; 32]>,
) -> Result<usize, JsError> {
    let b = bytes[i];
    if b == b'0' && !bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        out.push(0);
        return Ok(i + 1);
    }
    match mode {
        EscapeMode::Template => {
            let end = if b == b'0' { i + 2 } else { i + 1 };
            Err(syntax_at(
                "Octal escape sequences are not allowed in template literals",
                slash,
                end,
            ))
        }
        EscapeMode::String { strict: true } => {
            if b == b'8' || b == b'9' {
                Err(syntax_at(
                    "Invalid escape sequence in strict mode",
                    slash,
                    i + 1,
                ))
            } else {
                Err(syntax_at(
                    "Octal escape sequences are not allowed in strict mode",
                    i,
                    i + 1,
                ))
            }
        }
        EscapeMode::String { strict: false } if b <= b'7' => {
            let first = b - b'0';
            let mut value = u32::from(first);
            let mut next = i + 1;
            for _ in 0..(if first <= 3 { 2 } else { 1 }) {
                let Some(c) = bytes
                    .get(next)
                    .copied()
                    .filter(|&c| (b'0'..=b'7').contains(&c))
                else {
                    break;
                };
                value = value * 8 + u32::from(c - b'0');
                next += 1;
            }
            out.push(value as u16);
            Ok(next)
        }
        EscapeMode::String { strict: false } => {
            out.push(u16::from(b));
            Ok(i + 1)
        }
    }
}

/// Scans the leading template chunk starting after a backtick.
#[optimize(size)]
pub(super) fn lex_template_start(lexer: &mut Lexer, start: usize) -> Result<TokenKind, JsError> {
    let content_start = start + 1;
    let (content_end, has_sub) = scan_template_content(lexer, content_start)?;
    lexer.pos = (content_end + if has_sub { 2 } else { 1 }) as u32;
    Ok(if has_sub {
        TokenKind::TemplateHead
    } else {
        TokenKind::TemplateNoSub
    })
}

/// Scans a template continuation chunk starting just after `}`.
#[optimize(size)]
pub(super) fn lex_template_continue(
    lexer: &mut Lexer,
    after_brace: usize,
) -> Result<Token, JsError> {
    let (content_end, has_sub) = scan_template_content(lexer, after_brace)?;
    let kind = if has_sub {
        TokenKind::TemplateMiddle
    } else {
        TokenKind::TemplateTail
    };
    lexer.pos = (content_end + if has_sub { 2 } else { 1 }) as u32;
    Ok(Token {
        kind,
        span: Span::new(after_brace as u32, content_end as u32),
        line_terminator_before: false,
    })
}

#[optimize(size)]
fn scan_template_content(
    lexer: &mut Lexer,
    content_start: usize,
) -> Result<(usize, bool), JsError> {
    let bytes = lexer.bytes();
    let source = lexer.source;
    let mut pos = content_start;
    loop {
        let rest = &bytes[pos..];
        let stop = if rest.len() < LONG_SCAN {
            swar_template_stop_len(rest)
        } else {
            find_template_stop_long(rest)
        };
        pos += stop;
        let Some(&b) = bytes.get(pos) else {
            return Err(syntax_at(
                "Unexpected end of input",
                content_start,
                bytes.len(),
            ));
        };
        match b {
            b'`' => return Ok((pos, false)),
            b'$' if bytes.get(pos + 1) == Some(&b'{') => return Ok((pos, true)),
            b'$' => pos += 1,
            b'\\' => {
                let Some(next) = skip_escape(bytes, source, pos) else {
                    return Err(syntax_at(
                        "Unexpected end of input",
                        content_start,
                        bytes.len(),
                    ));
                };
                pos = next;
            }
            _ => pos += char_at(source, pos).len_utf8(),
        }
    }
}

fn find_template_stop_long(rest: &[u8]) -> usize {
    let Some(idx) = memchr3(b'`', b'$', b'\\', rest) else {
        return rest.len();
    };
    if rest[idx] == b'$' && rest.get(idx + 1) != Some(&b'{') {
        let next = &rest[idx + 1..];
        return idx + 1 + memchr3(b'`', b'$', b'\\', next).unwrap_or(next.len());
    }
    idx
}

/// Decodes one template quasi into raw and cooked strings.
#[optimize(size)]
pub(crate) fn decode_template_quasi(
    arena: &mut AstArena,
    source: &str,
    span: Span,
    tagged: bool,
    decode_surrogates: bool,
) -> Result<TemplateQuasi, JsError> {
    let bytes = source.as_bytes();
    let start = span.start as usize;
    let end = span.end as usize;
    let raw_slice = &bytes[start..end];
    if memchr2(b'\\', b'\r', raw_slice).is_none() && raw_slice.is_ascii() {
        let id = arena
            .strings
            .push_source_ascii(source, start, raw_slice.len());
        return Ok(TemplateQuasi {
            cooked: Some(id),
            raw: id,
        });
    }
    let raw_units = decode_units::<RAW_UNITS>(bytes, source, start, end, false, decode_surrogates)?;
    let raw = arena.strings.push_utf16(&raw_units);
    let cooked =
        match decode_units::<TEMPLATE_UNITS>(bytes, source, start, end, false, decode_surrogates) {
            Ok(units) => Some(arena.strings.push_utf16(&units)),
            Err(_) if tagged => None,
            Err(err) => return Err(err),
        };
    Ok(TemplateQuasi { cooked, raw })
}
