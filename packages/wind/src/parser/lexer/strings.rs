// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! String and template literal scanning and WTF-16 decoding.

use memchr::{memchr2, memchr3};
use smallvec::SmallVec;

use super::ident::{hex_val, parse_unicode_escape_cp};
use super::swar::{swar_string_stop_len, swar_template_stop_len};
use super::{is_line_terminator_char, Lexer, Token, TokenKind};
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::parser::ast::{AstArena, StrId, TemplateQuasi};

const LONG_SCAN: usize = 32;

fn char_at(source: &str, pos: usize) -> char {
    source[pos..].chars().next().unwrap_or('\0')
}

fn push_cp(out: &mut SmallVec<[u16; 32]>, cp: u32) {
    if cp <= 0xFFFF {
        out.push(cp as u16);
    } else {
        let scaled = cp - 0x10000;
        out.push(0xD800 + ((scaled >> 10) as u16));
        out.push(0xDC00 + ((scaled & 0x3FF) as u16));
    }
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

/// Lexes a single- or double-quoted string literal token. Raw U+2028/U+2029 are allowed.
pub(super) fn lex_string(lexer: &mut Lexer, start: usize) -> Result<TokenKind, JsError> {
    let quote = lexer.bytes[start];
    let mut pos = start + 1;
    loop {
        let rest = &lexer.bytes[pos..];
        let stop = if rest.len() < LONG_SCAN || quote == 0 {
            swar_string_stop_len(rest, quote)
        } else {
            find_string_stop_long(rest, quote)
        };
        pos += stop;
        let Some(&b) = lexer.bytes.get(pos) else {
            return Err(JsError::syntax(
                "Unterminated string literal",
                Span::new(start as u32, lexer.bytes.len() as u32),
            ));
        };
        if b == quote {
            lexer.pos = (pos + 1) as u32;
            return Ok(TokenKind::String);
        }
        if b == b'\\' {
            pos = skip_string_escape(lexer.bytes, lexer.source, pos, start)?;
            continue;
        }
        if b == b'\n' || b == b'\r' {
            return Err(JsError::syntax(
                "Unterminated string literal",
                Span::new(pos as u32, pos as u32 + 1),
            ));
        }
        if b >= 0x80 {
            let ch = char_at(lexer.source, pos);
            pos += ch.len_utf8();
        }
    }
}

fn find_string_stop_long(rest: &[u8], quote: u8) -> usize {
    let idx = match memchr2(quote, b'\\', rest) {
        Some(i) => i,
        None => rest.len(),
    };
    if let Some(nl) = memchr2(b'\n', b'\r', &rest[..idx]) {
        return nl;
    }
    idx
}

fn skip_string_escape(
    bytes: &[u8],
    source: &str,
    backslash: usize,
    literal_start: usize,
) -> Result<usize, JsError> {
    let next = backslash + 1;
    let Some(&b) = bytes.get(next) else {
        return Err(JsError::syntax(
            "Unterminated string literal",
            Span::new(literal_start as u32, bytes.len() as u32),
        ));
    };
    if b < 0x80 {
        if b == b'\r' {
            return Ok(if bytes.get(next + 1) == Some(&b'\n') {
                next + 2
            } else {
                next + 1
            });
        }
        return Ok(next + 1);
    }
    let ch = char_at(source, next);
    let _ = is_line_terminator_char(ch);
    Ok(next + ch.len_utf8())
}

/// Decodes a string literal token span into a UTF-16 arena string.
pub(crate) fn decode_string(
    arena: &mut AstArena,
    source: &str,
    span: Span,
    strict: bool,
    decode_surrogates: bool,
) -> Result<StrId, JsError> {
    let bytes = source.as_bytes();
    let start = span.start as usize;
    let end = span.end as usize;
    if end < start + 2 {
        return Err(JsError::syntax("Invalid string literal", span));
    }
    let inner_end = end - 1;
    let mut out: SmallVec<[u16; 32]> = SmallVec::new();
    let mut i = start + 1;
    while i < inner_end {
        let b = bytes[i];
        if b == b'\\' {
            i = decode_escape(
                bytes,
                source,
                i,
                inner_end,
                strict,
                decode_surrogates,
                &mut out,
            )?;
        } else if b >= 0x80 {
            let ch = char_at(source, i);
            push_char(&mut out, ch, decode_surrogates);
            i += ch.len_utf8();
        } else {
            out.push(u16::from(b));
            i += 1;
        }
    }
    Ok(arena.strings.push_utf16(&out))
}

fn decode_escape(
    bytes: &[u8],
    source: &str,
    slash: usize,
    limit: usize,
    strict: bool,
    decode_surrogates: bool,
    out: &mut SmallVec<[u16; 32]>,
) -> Result<usize, JsError> {
    let i = slash + 1;
    let Some(&b) = bytes.get(i) else {
        return Err(JsError::syntax(
            "Unterminated string literal",
            Span::new(slash as u32, limit as u32),
        ));
    };
    if b == b'\r' {
        return Ok(if bytes.get(i + 1) == Some(&b'\n') {
            i + 2
        } else {
            i + 1
        });
    }
    if b == b'\n' {
        return Ok(i + 1);
    }
    if b >= 0x80 {
        let ch = char_at(source, i);
        if is_line_terminator_char(ch) {
            return Ok(i + ch.len_utf8());
        }
        push_char(out, ch, decode_surrogates);
        return Ok(i + ch.len_utf8());
    }
    match b {
        b'n' => {
            out.push(0x000A);
            Ok(i + 1)
        }
        b'r' => {
            out.push(0x000D);
            Ok(i + 1)
        }
        b't' => {
            out.push(0x0009);
            Ok(i + 1)
        }
        b'b' => {
            out.push(0x0008);
            Ok(i + 1)
        }
        b'f' => {
            out.push(0x000C);
            Ok(i + 1)
        }
        b'v' => {
            out.push(0x000B);
            Ok(i + 1)
        }
        b'\\' | b'\'' | b'"' => {
            out.push(u16::from(b));
            Ok(i + 1)
        }
        b'0' => decode_zero_escape(bytes, i, strict, out),
        b'1'..=b'7' => decode_legacy_octal(bytes, i, strict, out),
        b'8' | b'9' => {
            if strict {
                return Err(JsError::syntax(
                    "Invalid escape sequence in strict mode",
                    Span::new(slash as u32, i as u32 + 1),
                ));
            }
            out.push(u16::from(b));
            Ok(i + 1)
        }
        b'x' => decode_hex_escape(bytes, slash, i, out),
        b'u' => decode_unicode_escape(bytes, slash, i, out),
        _ => {
            out.push(u16::from(b));
            Ok(i + 1)
        }
    }
}

fn decode_zero_escape(
    bytes: &[u8],
    i: usize,
    strict: bool,
    out: &mut SmallVec<[u16; 32]>,
) -> Result<usize, JsError> {
    if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        if strict {
            return Err(JsError::syntax(
                "Octal escape sequences are not allowed in strict mode",
                Span::new(i as u32, (i + 1) as u32),
            ));
        }
        if bytes.get(i + 1).is_some_and(|b| (b'0'..=b'7').contains(b)) {
            return decode_legacy_octal(bytes, i, strict, out);
        }
        out.push(0);
        return Ok(i + 1);
    }
    out.push(0);
    Ok(i + 1)
}

fn decode_legacy_octal(
    bytes: &[u8],
    i: usize,
    strict: bool,
    out: &mut SmallVec<[u16; 32]>,
) -> Result<usize, JsError> {
    if strict {
        return Err(JsError::syntax(
            "Octal escape sequences are not allowed in strict mode",
            Span::new(i as u32, (i + 1) as u32),
        ));
    }
    let first = bytes[i] - b'0';
    let mut value = u32::from(first);
    let mut next = i + 1;
    let max_more = if first <= 3 { 2 } else { 1 };
    for _ in 0..max_more {
        let Some(&b) = bytes.get(next) else {
            break;
        };
        if !(b'0'..=b'7').contains(&b) {
            break;
        }
        value = value * 8 + u32::from(b - b'0');
        next += 1;
    }
    out.push(value as u16);
    Ok(next)
}

fn decode_hex_escape(
    bytes: &[u8],
    slash: usize,
    i: usize,
    out: &mut SmallVec<[u16; 32]>,
) -> Result<usize, JsError> {
    let Some(h1) = bytes.get(i + 1).and_then(|b| hex_val(*b)) else {
        return Err(JsError::syntax(
            "Invalid hexadecimal escape sequence",
            Span::new(slash as u32, (i + 2).min(bytes.len()) as u32),
        ));
    };
    let Some(h2) = bytes.get(i + 2).and_then(|b| hex_val(*b)) else {
        return Err(JsError::syntax(
            "Invalid hexadecimal escape sequence",
            Span::new(slash as u32, (i + 3).min(bytes.len()) as u32),
        ));
    };
    out.push(u16::from((h1 << 4) | h2));
    Ok(i + 3)
}

fn decode_unicode_escape(
    bytes: &[u8],
    slash: usize,
    i: usize,
    out: &mut SmallVec<[u16; 32]>,
) -> Result<usize, JsError> {
    let (cp, next) = parse_unicode_escape_cp(bytes, slash)?;
    let _ = i;
    push_cp(out, cp);
    Ok(next)
}

/// Scans the leading template chunk starting after a backtick.
pub(super) fn lex_template_start(lexer: &mut Lexer, start: usize) -> Result<TokenKind, JsError> {
    let content_start = start + 1;
    let (content_end, has_sub) = scan_template_content(lexer, content_start)?;
    if has_sub {
        lexer.pos = (content_end + 2) as u32;
        Ok(TokenKind::TemplateHead)
    } else {
        lexer.pos = (content_end + 1) as u32;
        Ok(TokenKind::TemplateNoSub)
    }
}

/// Scans a template continuation chunk starting just after `}`.
pub(super) fn lex_template_continue(
    lexer: &mut Lexer,
    after_brace: usize,
) -> Result<Token, JsError> {
    let (content_end, has_sub) = scan_template_content(lexer, after_brace)?;
    let (kind, next_pos) = if has_sub {
        (TokenKind::TemplateMiddle, content_end + 2)
    } else {
        (TokenKind::TemplateTail, content_end + 1)
    };
    let Some(&end_byte) = lexer.bytes.get(next_pos - 1) else {
        return Err(JsError::syntax(
            "Unterminated template literal",
            Span::new(after_brace as u32, lexer.bytes.len() as u32),
        ));
    };
    let _ = end_byte;
    lexer.pos = next_pos as u32;
    Ok(Token {
        kind,
        span: Span::new(after_brace as u32, content_end as u32),
        line_terminator_before: false,
    })
}

fn scan_template_content(
    lexer: &mut Lexer,
    content_start: usize,
) -> Result<(usize, bool), JsError> {
    let bytes = lexer.bytes;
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
            return Err(JsError::syntax(
                "Unterminated template literal",
                Span::new(content_start as u32, bytes.len() as u32),
            ));
        };
        match b {
            b'`' => return Ok((pos, false)),
            b'$' if bytes.get(pos + 1) == Some(&b'{') => return Ok((pos, true)),
            b'$' => pos += 1,
            b'\\' => {
                pos += 1;
                let Some(&esc) = bytes.get(pos) else {
                    return Err(JsError::syntax(
                        "Unterminated template literal",
                        Span::new(content_start as u32, bytes.len() as u32),
                    ));
                };
                if esc == b'\r' {
                    pos += 1;
                    if bytes.get(pos) == Some(&b'\n') {
                        pos += 1;
                    }
                } else if esc >= 0x80 {
                    let ch = char_at(source, pos);
                    pos += ch.len_utf8();
                } else {
                    pos += 1;
                }
            }
            b if b >= 0x80 => {
                let ch = char_at(source, pos);
                pos += ch.len_utf8();
            }
            _ => pos += 1,
        }
    }
}

fn find_template_stop_long(rest: &[u8]) -> usize {
    match memchr3(b'`', b'$', b'\\', rest) {
        Some(idx) => {
            if rest[idx] == b'$' && rest.get(idx + 1) != Some(&b'{') {
                let next = &rest[idx + 1..];
                let found = memchr3(b'`', b'$', b'\\', next);
                return idx + 1 + found.unwrap_or(next.len());
            }
            idx
        }
        None => rest.len(),
    }
}

/// Decodes one template quasi into raw and cooked strings.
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
    let raw = build_template_raw(arena, bytes, source, start, end, decode_surrogates);
    let cooked = decode_template_cooked(bytes, source, span, tagged, decode_surrogates)?;
    let cooked_id = match cooked {
        Some(units) => Some(arena.strings.push_utf16(&units)),
        None => None,
    };
    Ok(TemplateQuasi {
        cooked: cooked_id,
        raw,
    })
}

fn build_template_raw(
    arena: &mut AstArena,
    bytes: &[u8],
    source: &str,
    start: usize,
    end: usize,
    decode_surrogates: bool,
) -> StrId {
    let mut out: SmallVec<[u16; 32]> = SmallVec::new();
    let mut i = start;
    while i < end {
        let b = bytes[i];
        if b == b'\r' {
            out.push(0x000A);
            i += 1;
            if bytes.get(i) == Some(&b'\n') && i < end {
                i += 1;
            }
            continue;
        }
        if b >= 0x80 {
            let ch = char_at(source, i);
            push_char(&mut out, ch, decode_surrogates);
            i += ch.len_utf8();
            continue;
        }
        out.push(u16::from(b));
        i += 1;
    }
    arena.strings.push_utf16(&out)
}

fn decode_template_cooked(
    bytes: &[u8],
    source: &str,
    span: Span,
    tagged: bool,
    decode_surrogates: bool,
) -> Result<Option<SmallVec<[u16; 32]>>, JsError> {
    let start = span.start as usize;
    let end = span.end as usize;
    let mut out: SmallVec<[u16; 32]> = SmallVec::new();
    let mut i = start;
    while i < end {
        let b = bytes[i];
        if b == b'\\' {
            let next = decode_template_escape(bytes, source, i, end, decode_surrogates, &mut out);
            match next {
                Ok(n) => i = n,
                Err(err) => {
                    if tagged {
                        return Ok(None);
                    }
                    return Err(err);
                }
            }
            continue;
        }
        if b == b'\r' {
            out.push(0x000A);
            i += 1;
            if bytes.get(i) == Some(&b'\n') && i < end {
                i += 1;
            }
            continue;
        }
        if b >= 0x80 {
            let ch = char_at(source, i);
            push_char(&mut out, ch, decode_surrogates);
            i += ch.len_utf8();
            continue;
        }
        out.push(u16::from(b));
        i += 1;
    }
    Ok(Some(out))
}

fn decode_template_escape(
    bytes: &[u8],
    source: &str,
    slash: usize,
    limit: usize,
    decode_surrogates: bool,
    out: &mut SmallVec<[u16; 32]>,
) -> Result<usize, JsError> {
    let i = slash + 1;
    let Some(&b) = bytes.get(i).filter(|_| i < limit) else {
        return Err(JsError::syntax(
            "Invalid escape sequence in template literal",
            Span::new(slash as u32, limit as u32),
        ));
    };
    if b == b'\r' {
        return Ok(if bytes.get(i + 1) == Some(&b'\n') {
            i + 2
        } else {
            i + 1
        });
    }
    if b == b'\n' {
        return Ok(i + 1);
    }
    if b >= 0x80 {
        let ch = char_at(source, i);
        if is_line_terminator_char(ch) {
            return Ok(i + ch.len_utf8());
        }
        push_char(out, ch, decode_surrogates);
        return Ok(i + ch.len_utf8());
    }
    match b {
        b'n' => {
            out.push(0x000A);
            Ok(i + 1)
        }
        b'r' => {
            out.push(0x000D);
            Ok(i + 1)
        }
        b't' => {
            out.push(0x0009);
            Ok(i + 1)
        }
        b'b' => {
            out.push(0x0008);
            Ok(i + 1)
        }
        b'f' => {
            out.push(0x000C);
            Ok(i + 1)
        }
        b'v' => {
            out.push(0x000B);
            Ok(i + 1)
        }
        b'\\' | b'\'' | b'"' | b'`' | b'$' => {
            out.push(u16::from(b));
            Ok(i + 1)
        }
        b'0' => {
            if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                return Err(JsError::syntax(
                    "Octal escape sequences are not allowed in template literals",
                    Span::new(slash as u32, (i + 2) as u32),
                ));
            }
            out.push(0);
            Ok(i + 1)
        }
        b'1'..=b'9' => Err(JsError::syntax(
            "Octal escape sequences are not allowed in template literals",
            Span::new(slash as u32, (i + 1) as u32),
        )),
        b'x' => decode_hex_escape(bytes, slash, i, out),
        b'u' => decode_unicode_escape(bytes, slash, i, out),
        _ => {
            out.push(u16::from(b));
            Ok(i + 1)
        }
    }
}
