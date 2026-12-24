// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Identifier and keyword lexing including `\uXXXX` and `\u{XXXXX}` escapes.

use super::swar::ascii_ident_continue_len;
use super::syntax_at;
use super::{Kw, TokenKind};
use crate::error::Span;
use crate::parser::PError as JsError;

#[inline]
pub(super) fn is_ascii_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

/// Code points in `ID_Start`/`ID_Continue` but not in `XID_*`.
#[inline]
fn is_id_only(ch: char, start: bool) -> bool {
    let common = matches!(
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
    );
    common || (start && matches!(ch, '\u{0E33}' | '\u{0EB3}' | '\u{FF9E}' | '\u{FF9F}'))
}

#[inline]
pub(super) fn is_ident_start_char(ch: char) -> bool {
    if ch.is_ascii() {
        return is_ascii_ident_start(ch as u8);
    }
    is_id_only(ch, true) || unicode_ident::is_xid_start(ch)
}

#[inline]
pub(super) fn is_ident_continue_char(ch: char) -> bool {
    if ch.is_ascii() {
        return ch.is_ascii_alphanumeric() || ch == '_' || ch == '$';
    }
    ch == '\u{200C}'
        || ch == '\u{200D}'
        || is_id_only(ch, false)
        || unicode_ident::is_xid_continue(ch)
}

#[optimize(size)]
fn unicode_escape_error(start: usize, end: usize) -> JsError {
    syntax_at("Invalid Unicode escape sequence", start, end)
}

#[optimize(size)]
fn ident_escape_error(start: usize, end: usize) -> JsError {
    syntax_at("Invalid Unicode escape sequence in identifier", start, end)
}

/// Parses a `\uXXXX` or `\u{XXXXX}` escape from `pos` and returns `(cp, next)`.
#[optimize(size)]
pub(crate) fn parse_unicode_escape_cp(bytes: &[u8], pos: usize) -> Result<(u32, usize), JsError> {
    if bytes.get(pos) != Some(&b'\\') || bytes.get(pos + 1) != Some(&b'u') {
        return Err(unicode_escape_error(pos, (pos + 1).min(bytes.len())));
    }
    if bytes.get(pos + 2) == Some(&b'{') {
        parse_braced_unescape(bytes, pos)
    } else {
        parse_four_hex_unescape(bytes, pos)
    }
}

#[optimize(size)]
fn parse_braced_unescape(bytes: &[u8], pos: usize) -> Result<(u32, usize), JsError> {
    let mut i = pos + 3;
    let mut value = 0u32;
    let mut digits = 0u32;
    while let Some(&b) = bytes.get(i) {
        if b == b'}' {
            break;
        }
        let Some(d) = hex_val(b) else {
            return Err(unicode_escape_error(pos, i + 1));
        };
        value = value.saturating_mul(16).saturating_add(u32::from(d));
        if value > 0x10FFFF {
            return Err(syntax_at("Undefined Unicode code-point", pos, i + 1));
        }
        digits += 1;
        i += 1;
    }
    if digits == 0 || bytes.get(i) != Some(&b'}') {
        return Err(unicode_escape_error(pos, (i + 1).min(bytes.len())));
    }
    Ok((value, i + 1))
}

#[optimize(size)]
fn parse_four_hex_unescape(bytes: &[u8], pos: usize) -> Result<(u32, usize), JsError> {
    let mut value = 0u32;
    for offset in 0..4 {
        let i = pos + 2 + offset;
        let Some(d) = bytes.get(i).copied().and_then(hex_val) else {
            return Err(unicode_escape_error(
                pos,
                bytes.get(i).map_or(bytes.len(), |_| i + 1),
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
            if !char::from_u32(cp).is_some_and(is_ident_continue_char) {
                return Err(ident_escape_error(pos, next));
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
        return Err(syntax_at(
            "Unexpected end of input",
            token_start,
            token_start,
        ));
    };
    if b == b'\\' {
        let (cp, next) = parse_unicode_escape_cp(bytes, pos)?;
        if !char::from_u32(cp).is_some_and(is_ident_start_char) {
            return Err(ident_escape_error(pos, next));
        }
        *has_escape = true;
        return Ok(next);
    }
    if b < 0x80 {
        return if is_ascii_ident_start(b) {
            Ok(pos + 1)
        } else {
            Err(syntax_at(
                "Invalid or unexpected token",
                token_start,
                pos + 1,
            ))
        };
    }
    let ch = source[pos..].chars().next().unwrap_or('\0');
    if !is_ident_start_char(ch) {
        return Err(syntax_at(
            "Invalid or unexpected token",
            token_start,
            pos + ch.len_utf8(),
        ));
    }
    Ok(pos + ch.len_utf8())
}

/// Decodes an identifier span containing Unicode escapes into UTF-8.
#[optimize(size)]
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
                return Err(ident_escape_error(i, next));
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

const KEYWORD_DATA: [(&[u8], Kw); 36] = [
    (b"break", Kw::Break),
    (b"case", Kw::Case),
    (b"catch", Kw::Catch),
    (b"class", Kw::Class),
    (b"const", Kw::Const),
    (b"continue", Kw::Continue),
    (b"debugger", Kw::Debugger),
    (b"default", Kw::Default),
    (b"delete", Kw::Delete),
    (b"do", Kw::Do),
    (b"else", Kw::Else),
    (b"enum", Kw::Enum),
    (b"export", Kw::Export),
    (b"extends", Kw::Extends),
    (b"false", Kw::False),
    (b"finally", Kw::Finally),
    (b"for", Kw::For),
    (b"function", Kw::Function),
    (b"if", Kw::If),
    (b"import", Kw::Import),
    (b"in", Kw::In),
    (b"instanceof", Kw::Instanceof),
    (b"new", Kw::New),
    (b"null", Kw::Null),
    (b"return", Kw::Return),
    (b"super", Kw::Super),
    (b"switch", Kw::Switch),
    (b"this", Kw::This),
    (b"throw", Kw::Throw),
    (b"true", Kw::True),
    (b"try", Kw::Try),
    (b"typeof", Kw::Typeof),
    (b"var", Kw::Var),
    (b"void", Kw::Void),
    (b"while", Kw::While),
    (b"with", Kw::With),
];

const fn keyword_lengths() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0usize;
    while i < KEYWORD_DATA.len() {
        let word = KEYWORD_DATA[i].0;
        table[word[0] as usize] |= 1u16 << (word.len() - 2);
        i += 1;
    }
    table
}

static KEYWORD_LENGTHS: [u16; 256] = keyword_lengths();

#[inline(always)]
pub(super) fn maybe_keyword(first: u8, len: usize) -> bool {
    (2..=10).contains(&len) && (KEYWORD_LENGTHS[first as usize] & (1u16 << (len - 2))) != 0
}

pub(super) fn keyword_or_ident(bytes: &[u8]) -> TokenKind {
    let ident = TokenKind::Ident { has_escape: false };
    let kw = match bytes.len() {
        2 => match bytes {
            b"do" => Kw::Do,
            b"if" => Kw::If,
            b"in" => Kw::In,
            _ => return ident,
        },
        3 => match bytes {
            b"for" => Kw::For,
            b"new" => Kw::New,
            b"try" => Kw::Try,
            b"var" => Kw::Var,
            _ => return ident,
        },
        4 => match bytes {
            b"case" => Kw::Case,
            b"else" => Kw::Else,
            b"enum" => Kw::Enum,
            b"null" => Kw::Null,
            b"this" => Kw::This,
            b"true" => Kw::True,
            b"void" => Kw::Void,
            b"with" => Kw::With,
            _ => return ident,
        },
        5 => match bytes {
            b"break" => Kw::Break,
            b"catch" => Kw::Catch,
            b"class" => Kw::Class,
            b"const" => Kw::Const,
            b"false" => Kw::False,
            b"super" => Kw::Super,
            b"throw" => Kw::Throw,
            b"while" => Kw::While,
            _ => return ident,
        },
        6 => match bytes {
            b"delete" => Kw::Delete,
            b"export" => Kw::Export,
            b"import" => Kw::Import,
            b"return" => Kw::Return,
            b"switch" => Kw::Switch,
            b"typeof" => Kw::Typeof,
            _ => return ident,
        },
        7 => match bytes {
            b"default" => Kw::Default,
            b"extends" => Kw::Extends,
            b"finally" => Kw::Finally,
            _ => return ident,
        },
        8 => match bytes {
            b"continue" => Kw::Continue,
            b"debugger" => Kw::Debugger,
            b"function" => Kw::Function,
            _ => return ident,
        },
        10 => match bytes {
            b"instanceof" => Kw::Instanceof,
            _ => return ident,
        },
        _ => return ident,
    };
    TokenKind::Keyword(kw)
}
