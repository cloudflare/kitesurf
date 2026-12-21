// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Identifier and keyword lexing including `\uXXXX` and `\u{XXXXX}` escapes.

use super::swar::ascii_ident_continue_len;
use super::{Kw, TokenKind};
use crate::parser::PError as JsError;
use crate::error::Span;

pub(super) use super::swar::ascii_ident_continue_len as ascii_ident_len;

#[inline]
pub(super) fn is_ascii_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

/// Code points in `ID_Start` but not in `XID_Start`.
#[inline]
fn is_id_only_start(ch: char) -> bool {
    matches!(
        ch,
        '\u{037A}'
            | '\u{0E33}'
            | '\u{0EB3}'
            | '\u{309B}'
            | '\u{309C}'
            | '\u{FC5E}'..='\u{FC63}'
            | '\u{FDFA}'..='\u{FDFB}'
            | '\u{FE70}'
            | '\u{FE72}'
            | '\u{FE74}'
            | '\u{FE76}'
            | '\u{FE78}'
            | '\u{FE7A}'
            | '\u{FE7C}'
            | '\u{FE7E}'
            | '\u{FF9E}'
            | '\u{FF9F}'
    )
}

/// Code points in `ID_Continue` but not in `XID_Continue`.
#[inline]
fn is_id_only_continue(ch: char) -> bool {
    matches!(
        ch,
        '\u{037A}'
            | '\u{309B}'
            | '\u{309C}'
            | '\u{FC5E}'..='\u{FC63}'
            | '\u{FDFA}'..='\u{FDFB}'
            | '\u{FE70}'
            | '\u{FE72}'
            | '\u{FE74}'
            | '\u{FE76}'
            | '\u{FE78}'
            | '\u{FE7A}'
            | '\u{FE7C}'
            | '\u{FE7E}'
    )
}

#[inline]
pub(super) fn is_ident_start_char(ch: char) -> bool {
    if ch.is_ascii() {
        return is_ascii_ident_start(ch as u8);
    }
    is_id_only_start(ch) || unicode_ident::is_xid_start(ch)
}

#[inline]
pub(super) fn is_ident_continue_char(ch: char) -> bool {
    if ch.is_ascii() {
        return ch.is_ascii_alphanumeric() || ch == '_' || ch == '$';
    }
    ch == '\u{200C}'
        || ch == '\u{200D}'
        || is_id_only_continue(ch)
        || unicode_ident::is_xid_continue(ch)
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
    if !private && bytes.get(start).is_some_and(|&b| is_ascii_ident_start(b)) {
        let mut end = start + 1;
        end += ascii_ident_continue_len(&bytes[end..]);
        if let Some(&b) = bytes.get(end)
            && (b == b'\\' || b >= 0x80)
        {
            return lex_ident_general(start, source, bytes, private);
        }
        return Ok((end, keyword_or_ident(&bytes[start..end])));
    }
    lex_ident_general(start, source, bytes, private)
}

fn lex_ident_general(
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
        keyword_or_ident(&bytes[start..pos])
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

const fn kw_lengths_lut() -> [u16; 128] {
    let mut table = [0u16; 128];
    table[b'b' as usize] = 8;
    table[b'c' as usize] = 76;
    table[b'd' as usize] = 113;
    table[b'e' as usize] = 52;
    table[b'f' as usize] = 106;
    table[b'i' as usize] = 273;
    table[b'n' as usize] = 6;
    table[b'r' as usize] = 16;
    table[b's' as usize] = 24;
    table[b't' as usize] = 30;
    table[b'v' as usize] = 6;
    table[b'w' as usize] = 12;
    table
}

static KW_LENGTHS: [u16; 128] = kw_lengths_lut();

pub(super) fn keyword_tag(bytes: &[u8]) -> Option<Kw> {
    let first = *bytes.first()?;
    if first >= 128 {
        return None;
    }
    let len = bytes.len();
    if !(2..=10).contains(&len) || (KW_LENGTHS[first as usize] & (1u16 << (len - 2))) == 0 {
        return None;
    }
    match first {
        b'b' => match bytes {
            b"break" => Some(Kw::Break),
            _ => None,
        },
        b'c' => match bytes {
            b"case" => Some(Kw::Case),
            b"catch" => Some(Kw::Catch),
            b"class" => Some(Kw::Class),
            b"const" => Some(Kw::Const),
            b"continue" => Some(Kw::Continue),
            _ => None,
        },
        b'd' => match bytes {
            b"debugger" => Some(Kw::Debugger),
            b"default" => Some(Kw::Default),
            b"delete" => Some(Kw::Delete),
            b"do" => Some(Kw::Do),
            _ => None,
        },
        b'e' => match bytes {
            b"else" => Some(Kw::Else),
            b"enum" => Some(Kw::Enum),
            b"export" => Some(Kw::Export),
            b"extends" => Some(Kw::Extends),
            _ => None,
        },
        b'f' => match bytes {
            b"false" => Some(Kw::False),
            b"finally" => Some(Kw::Finally),
            b"for" => Some(Kw::For),
            b"function" => Some(Kw::Function),
            _ => None,
        },
        b'i' => match bytes {
            b"if" => Some(Kw::If),
            b"import" => Some(Kw::Import),
            b"in" => Some(Kw::In),
            b"instanceof" => Some(Kw::Instanceof),
            _ => None,
        },
        b'n' => match bytes {
            b"new" => Some(Kw::New),
            b"null" => Some(Kw::Null),
            _ => None,
        },
        b'r' => match bytes {
            b"return" => Some(Kw::Return),
            _ => None,
        },
        b's' => match bytes {
            b"super" => Some(Kw::Super),
            b"switch" => Some(Kw::Switch),
            _ => None,
        },
        b't' => match bytes {
            b"this" => Some(Kw::This),
            b"throw" => Some(Kw::Throw),
            b"true" => Some(Kw::True),
            b"try" => Some(Kw::Try),
            b"typeof" => Some(Kw::Typeof),
            _ => None,
        },
        b'v' => match bytes {
            b"var" => Some(Kw::Var),
            b"void" => Some(Kw::Void),
            _ => None,
        },
        b'w' => match bytes {
            b"while" => Some(Kw::While),
            b"with" => Some(Kw::With),
            _ => None,
        },
        _ => None,
    }
}

fn keyword_or_ident(bytes: &[u8]) -> TokenKind {
    match keyword_tag(bytes) {
        Some(kw) => TokenKind::Keyword(kw),
        None => TokenKind::Ident { has_escape: false },
    }
}
