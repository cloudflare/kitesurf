// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Identifier and keyword lexing including `\uXXXX` and `\u{XXXXX}` escapes.

use super::swar::ascii_ident_continue_len;
use super::{Kw, TokenKind};
use crate::error::{JsError, Span};

#[inline]
pub(super) fn is_ascii_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

/// Returns `true` for a code point allowed in `IdentifierStart`.
#[inline]
pub(super) fn is_ident_start_char(ch: char) -> bool {
    if ch.is_ascii() {
        return is_ascii_ident_start(ch as u8);
    }
    unicode_ident::is_xid_start(ch)
}

/// Returns `true` for a code point allowed in `IdentifierPart`.
#[inline]
pub(super) fn is_ident_continue_char(ch: char) -> bool {
    if ch.is_ascii() {
        return ch.is_ascii_alphanumeric() || ch == '_' || ch == '$';
    }
    ch == '\u{200C}' || ch == '\u{200D}' || unicode_ident::is_xid_continue(ch)
}

#[inline]
fn is_ident_start_cp(cp: u32) -> bool {
    char::from_u32(cp).is_some_and(is_ident_start_char)
}

#[inline]
fn is_ident_continue_cp(cp: u32) -> bool {
    char::from_u32(cp).is_some_and(is_ident_continue_char)
}

/// Parses a `\uXXXX` or `\u{XXXXX}` escape from `pos` and returns `(cp, next)`.
pub(crate) fn parse_unicode_escape_cp(bytes: &[u8], pos: usize) -> Result<(u32, usize), JsError> {
    let err_span = Span::new(pos as u32, (pos + 1).min(bytes.len()) as u32);
    if bytes.get(pos) != Some(&b'\\') || bytes.get(pos + 1) != Some(&b'u') {
        return Err(JsError::syntax("Invalid Unicode escape sequence", err_span));
    }
    if bytes.get(pos + 2) == Some(&b'{') {
        parse_braced_unescape(bytes, pos)
    } else {
        parse_four_hex_unescape(bytes, pos)
    }
}

fn parse_braced_unescape(bytes: &[u8], pos: usize) -> Result<(u32, usize), JsError> {
    let mut i = pos + 3;
    let mut value: u32 = 0;
    let mut digits = 0u32;
    while let Some(&b) = bytes.get(i) {
        if b == b'}' {
            break;
        }
        let Some(d) = hex_val(b) else {
            return Err(JsError::syntax(
                "Invalid Unicode escape sequence",
                Span::new(pos as u32, (i + 1) as u32),
            ));
        };
        value = value.saturating_mul(16).saturating_add(u32::from(d));
        if value > 0x10FFFF {
            return Err(JsError::syntax(
                "Unicode code point out of range",
                Span::new(pos as u32, (i + 1) as u32),
            ));
        }
        digits += 1;
        i += 1;
    }
    if digits == 0 || bytes.get(i) != Some(&b'}') {
        return Err(JsError::syntax(
            "Invalid Unicode escape sequence",
            Span::new(pos as u32, (i + 1).min(bytes.len()) as u32),
        ));
    }
    Ok((value, i + 1))
}

fn parse_four_hex_unescape(bytes: &[u8], pos: usize) -> Result<(u32, usize), JsError> {
    let mut value = 0u32;
    for offset in 0..4 {
        let i = pos + 2 + offset;
        let Some(&b) = bytes.get(i) else {
            return Err(JsError::syntax(
                "Invalid Unicode escape sequence",
                Span::new(pos as u32, bytes.len() as u32),
            ));
        };
        let Some(d) = hex_val(b) else {
            return Err(JsError::syntax(
                "Invalid Unicode escape sequence",
                Span::new(pos as u32, (i + 1) as u32),
            ));
        };
        value = (value << 4) | u32::from(d);
    }
    Ok((value, pos + 6))
}

/// Decodes a single hex digit.
#[inline]
pub(crate) fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Scans an identifier starting at `start`, returning `(end, token_kind)`.
pub(super) fn lex_ident(
    start: usize,
    source: &str,
    bytes: &[u8],
    private: bool,
) -> Result<(usize, TokenKind), JsError> {
    let mut pos = start + usize::from(private);
    let mut has_escape = false;
    pos = scan_ident_start(pos, source, bytes, start, &mut has_escape)?;
    loop {
        let ascii = ascii_ident_continue_len(&bytes[pos..]);
        pos += ascii;
        let Some(&b) = bytes.get(pos) else {
            break;
        };
        if b == b'\\' {
            let (cp, next) = parse_unicode_escape_cp(bytes, pos)?;
            if !is_ident_continue_cp(cp) {
                return Err(JsError::syntax(
                    "Invalid Unicode escape sequence in identifier",
                    Span::new(pos as u32, next as u32),
                ));
            }
            has_escape = true;
            pos = next;
        } else if b >= 0x80 {
            let ch = source[pos..].chars().next().unwrap_or('\0');
            if !is_ident_continue_char(ch) {
                break;
            }
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    if private {
        return Ok((pos, TokenKind::PrivateIdent { has_escape }));
    }
    let kind = if has_escape {
        TokenKind::Ident { has_escape: true }
    } else {
        keyword_or_ident(&source[start..pos])
    };
    Ok((pos, kind))
}

fn scan_ident_start(
    pos: usize,
    source: &str,
    bytes: &[u8],
    token_start: usize,
    has_escape: &mut bool,
) -> Result<usize, JsError> {
    let Some(&b) = bytes.get(pos) else {
        return Err(JsError::syntax(
            "Unexpected end of input",
            Span::new(token_start as u32, token_start as u32),
        ));
    };
    if b == b'\\' {
        let (cp, next) = parse_unicode_escape_cp(bytes, pos)?;
        if !is_ident_start_cp(cp) {
            return Err(JsError::syntax(
                "Invalid Unicode escape sequence in identifier",
                Span::new(pos as u32, next as u32),
            ));
        }
        *has_escape = true;
        return Ok(next);
    }
    if b < 0x80 {
        return if is_ascii_ident_start(b) {
            Ok(pos + 1)
        } else {
            Err(JsError::syntax(
                "Invalid or unexpected token",
                Span::new(token_start as u32, pos as u32 + 1),
            ))
        };
    }
    let ch = source[pos..].chars().next().unwrap_or('\0');
    if !is_ident_start_char(ch) {
        return Err(JsError::syntax(
            "Invalid or unexpected token",
            Span::new(token_start as u32, (pos + ch.len_utf8()) as u32),
        ));
    }
    Ok(pos + ch.len_utf8())
}

/// Decodes an identifier span containing Unicode escapes into UTF-8.
pub(crate) fn decode_identifier(source: &str, span: Span) -> Result<String, JsError> {
    let bytes = source.as_bytes();
    let start = span.start as usize;
    let end = span.end as usize;
    let mut out = String::with_capacity(end - start);
    let mut i = start;
    while i < end {
        let b = bytes[i];
        if b == b'\\' {
            let (cp, next) = parse_unicode_escape_cp(bytes, i)?;
            let Some(ch) = char::from_u32(cp) else {
                return Err(JsError::syntax(
                    "Invalid Unicode escape sequence in identifier",
                    Span::new(i as u32, next as u32),
                ));
            };
            out.push(ch);
            i = next;
            continue;
        }
        if b < 0x80 {
            out.push(b as char);
            i += 1;
            continue;
        }
        let ch = source[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok(out)
}

fn keyword_or_ident(text: &str) -> TokenKind {
    let kw = match text {
        "break" => Some(Kw::Break),
        "case" => Some(Kw::Case),
        "catch" => Some(Kw::Catch),
        "class" => Some(Kw::Class),
        "const" => Some(Kw::Const),
        "continue" => Some(Kw::Continue),
        "debugger" => Some(Kw::Debugger),
        "default" => Some(Kw::Default),
        "delete" => Some(Kw::Delete),
        "do" => Some(Kw::Do),
        "else" => Some(Kw::Else),
        "enum" => Some(Kw::Enum),
        "export" => Some(Kw::Export),
        "extends" => Some(Kw::Extends),
        "false" => Some(Kw::False),
        "finally" => Some(Kw::Finally),
        "for" => Some(Kw::For),
        "function" => Some(Kw::Function),
        "if" => Some(Kw::If),
        "import" => Some(Kw::Import),
        "in" => Some(Kw::In),
        "instanceof" => Some(Kw::Instanceof),
        "new" => Some(Kw::New),
        "null" => Some(Kw::Null),
        "return" => Some(Kw::Return),
        "super" => Some(Kw::Super),
        "switch" => Some(Kw::Switch),
        "this" => Some(Kw::This),
        "throw" => Some(Kw::Throw),
        "true" => Some(Kw::True),
        "try" => Some(Kw::Try),
        "typeof" => Some(Kw::Typeof),
        "var" => Some(Kw::Var),
        "void" => Some(Kw::Void),
        "while" => Some(Kw::While),
        "with" => Some(Kw::With),
        _ => None,
    };
    match kw {
        Some(kw) => TokenKind::Keyword(kw),
        None => TokenKind::Ident { has_escape: false },
    }
}
