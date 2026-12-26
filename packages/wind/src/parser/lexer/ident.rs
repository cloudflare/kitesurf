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

const fn ident_cont_bool_lut() -> [bool; 256] {
    let mut table = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        table[i] = b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
        i += 1;
    }
    table
}

pub(super) static IDENT_CONT: [bool; 256] = ident_cont_bool_lut();

const SWAR_H: u64 = 0x8080_8080_8080_8080;
const SWAR_ONES: u64 = 0x0101_0101_0101_0101;

// Setting bit 7 before subtracting 1 prevents zero lanes from borrowing into
// the next byte, so '$' and '_' matches cannot corrupt adjacent '%' or '^'.
#[inline(always)]
fn swar_ident_invalid(w: u64) -> u64 {
    const LOWER_BIT: u64 = 0x2020_2020_2020_2020;
    const ADD_A: u64 = (0x80 - b'a') as u64 * SWAR_ONES;
    const ADD_Z1: u64 = (0x80 - b'z' - 1) as u64 * SWAR_ONES;
    const ADD_0: u64 = (0x80 - b'0') as u64 * SWAR_ONES;
    const ADD_91: u64 = (0x80 - b'9' - 1) as u64 * SWAR_ONES;
    const UND: u64 = (b'_' as u64) * SWAR_ONES;
    const DOL: u64 = (b'$' as u64) * SWAR_ONES;
    let lower = w | LOWER_BIT;
    let alpha = lower.wrapping_add(ADD_A) & !lower.wrapping_add(ADD_Z1);
    let digit = w.wrapping_add(ADD_0) & !w.wrapping_add(ADD_91);
    let vu = w ^ UND;
    let und = !((vu | SWAR_H).wrapping_sub(SWAR_ONES));
    let vd = w ^ DOL;
    let dol = !((vd | SWAR_H).wrapping_sub(SWAR_ONES));
    !(alpha | digit | und | dol) & SWAR_H
}

#[inline(always)]
pub(super) fn scan_ascii_ident_end(bytes: &[u8], start: usize) -> (usize, bool) {
    let len = bytes.len();
    let mut end = start + 1;
    if end >= len {
        return (end, false);
    }
    let c1 = bytes[end];
    if !IDENT_CONT[c1 as usize] {
        return (end, c1 == b'\\' || c1 >= 0x80);
    }
    end += 1;
    while let Some(chunk) = bytes.get(end..end + 8) {
        let Ok(arr) = <[u8; 8]>::try_from(chunk) else {
            break;
        };
        let w = u64::from_le_bytes(arr);
        if w & SWAR_H != 0 {
            break;
        }
        let inv = swar_ident_invalid(w);
        if inv != 0 {
            let tz = inv.trailing_zeros();
            let stop = (w >> (tz & !7)) as u8;
            return (end + (tz >> 3) as usize, stop == b'\\');
        }
        end += 8;
    }
    while end < len {
        let c = bytes[end];
        if !IDENT_CONT[c as usize] {
            return (end, c == b'\\' || c >= 0x80);
        }
        end += 1;
    }
    (end, false)
}

const KW_FIRST_MASK: u32 = (1 << (b'b' - b'a'))
    | (1 << (b'c' - b'a'))
    | (1 << (b'd' - b'a'))
    | (1 << (b'e' - b'a'))
    | (1 << (b'f' - b'a'))
    | (1 << (b'i' - b'a'))
    | (1 << (b'n' - b'a'))
    | (1 << (b'r' - b'a'))
    | (1 << (b's' - b'a'))
    | (1 << (b't' - b'a'))
    | (1 << (b'v' - b'a'))
    | (1 << (b'w' - b'a'));

#[inline(always)]
pub(super) fn ident_or_keyword_checked(
    bytes: &[u8],
    start: usize,
    end: usize,
    first: u8,
) -> TokenKind {
    let len = end - start;
    let off = first.wrapping_sub(b'a');
    if len == 1 || off >= 26 || ((KW_FIRST_MASK >> off) & 1) == 0 {
        return TokenKind::Ident { has_escape: false };
    }
    if first == b't' && len == 4 && bytes.get(start..start + 4) == Some(b"this".as_slice()) {
        return TokenKind::Keyword(Kw::This);
    }
    if maybe_keyword(first, len)
        && let Some(word) = bytes.get(start..end)
        && let Some(kw) = keyword_checked(word)
    {
        return TokenKind::Keyword(kw);
    }
    TokenKind::Ident { has_escape: false }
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

const fn w2(s: &[u8; 2]) -> u16 {
    u16::from_le_bytes(*s)
}

const fn w4(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

const fn w8(s: &[u8; 8]) -> u64 {
    u64::from_le_bytes(*s)
}

#[inline(always)]
fn kw_len2(bytes: &[u8]) -> Option<Kw> {
    const DO: u16 = w2(b"do");
    const IF: u16 = w2(b"if");
    const IN: u16 = w2(b"in");
    let Ok(arr) = <[u8; 2]>::try_from(bytes) else {
        return None;
    };
    match u16::from_le_bytes(arr) {
        DO => Some(Kw::Do),
        IF => Some(Kw::If),
        IN => Some(Kw::In),
        _ => None,
    }
}

#[inline(always)]
fn kw_len3(bytes: &[u8]) -> Option<Kw> {
    match bytes {
        b"for" => Some(Kw::For),
        b"new" => Some(Kw::New),
        b"try" => Some(Kw::Try),
        b"var" => Some(Kw::Var),
        _ => None,
    }
}

#[inline(always)]
fn kw_len4(bytes: &[u8]) -> Option<Kw> {
    const CASE: u32 = w4(b"case");
    const ELSE: u32 = w4(b"else");
    const ENUM: u32 = w4(b"enum");
    const NULL: u32 = w4(b"null");
    const THIS: u32 = w4(b"this");
    const TRUE: u32 = w4(b"true");
    const VOID: u32 = w4(b"void");
    const WITH: u32 = w4(b"with");
    let Ok(arr) = <[u8; 4]>::try_from(bytes) else {
        return None;
    };
    match u32::from_le_bytes(arr) {
        CASE => Some(Kw::Case),
        ELSE => Some(Kw::Else),
        ENUM => Some(Kw::Enum),
        NULL => Some(Kw::Null),
        THIS => Some(Kw::This),
        TRUE => Some(Kw::True),
        VOID => Some(Kw::Void),
        WITH => Some(Kw::With),
        _ => None,
    }
}

#[inline(always)]
fn kw_len5(bytes: &[u8]) -> Option<Kw> {
    const BREA: u32 = w4(b"brea");
    const CATC: u32 = w4(b"catc");
    const CLAS: u32 = w4(b"clas");
    const CONS: u32 = w4(b"cons");
    const FALS: u32 = w4(b"fals");
    const SUPE: u32 = w4(b"supe");
    const THRO: u32 = w4(b"thro");
    const WHIL: u32 = w4(b"whil");
    let Ok(arr) = <[u8; 5]>::try_from(bytes) else {
        return None;
    };
    let head = u32::from_le_bytes([arr[0], arr[1], arr[2], arr[3]]);
    match (head, arr[4]) {
        (BREA, b'k') => Some(Kw::Break),
        (CATC, b'h') => Some(Kw::Catch),
        (CLAS, b's') => Some(Kw::Class),
        (CONS, b't') => Some(Kw::Const),
        (FALS, b'e') => Some(Kw::False),
        (SUPE, b'r') => Some(Kw::Super),
        (THRO, b'w') => Some(Kw::Throw),
        (WHIL, b'e') => Some(Kw::While),
        _ => None,
    }
}

#[inline(always)]
fn kw_len6(bytes: &[u8]) -> Option<Kw> {
    const DELE: u32 = w4(b"dele");
    const EXPO: u32 = w4(b"expo");
    const IMPO: u32 = w4(b"impo");
    const RETU: u32 = w4(b"retu");
    const SWIT: u32 = w4(b"swit");
    const TYPE: u32 = w4(b"type");
    const TE: u16 = w2(b"te");
    const RT: u16 = w2(b"rt");
    const RN: u16 = w2(b"rn");
    const CH: u16 = w2(b"ch");
    const OF: u16 = w2(b"of");
    let Ok(arr) = <[u8; 6]>::try_from(bytes) else {
        return None;
    };
    let head = u32::from_le_bytes([arr[0], arr[1], arr[2], arr[3]]);
    let tail = u16::from_le_bytes([arr[4], arr[5]]);
    match (head, tail) {
        (DELE, TE) => Some(Kw::Delete),
        (EXPO, RT) => Some(Kw::Export),
        (IMPO, RT) => Some(Kw::Import),
        (RETU, RN) => Some(Kw::Return),
        (SWIT, CH) => Some(Kw::Switch),
        (TYPE, OF) => Some(Kw::Typeof),
        _ => None,
    }
}

#[inline(always)]
fn kw_len7(bytes: &[u8]) -> Option<Kw> {
    match bytes {
        b"default" => Some(Kw::Default),
        b"extends" => Some(Kw::Extends),
        b"finally" => Some(Kw::Finally),
        _ => None,
    }
}

#[inline(always)]
fn kw_len8(bytes: &[u8]) -> Option<Kw> {
    const CONTINUE: u64 = w8(b"continue");
    const DEBUGGER: u64 = w8(b"debugger");
    const FUNCTION: u64 = w8(b"function");
    let Ok(arr) = <[u8; 8]>::try_from(bytes) else {
        return None;
    };
    match u64::from_le_bytes(arr) {
        CONTINUE => Some(Kw::Continue),
        DEBUGGER => Some(Kw::Debugger),
        FUNCTION => Some(Kw::Function),
        _ => None,
    }
}

pub(super) fn keyword_checked(bytes: &[u8]) -> Option<Kw> {
    match bytes.len() {
        2 => kw_len2(bytes),
        3 => kw_len3(bytes),
        4 => kw_len4(bytes),
        5 => kw_len5(bytes),
        6 => kw_len6(bytes),
        7 => kw_len7(bytes),
        8 => kw_len8(bytes),
        10 if bytes == b"instanceof" => Some(Kw::Instanceof),
        _ => None,
    }
}

pub(super) fn keyword_or_ident(bytes: &[u8]) -> TokenKind {
    if let Some(&first) = bytes.first()
        && maybe_keyword(first, bytes.len())
        && let Some(kw) = keyword_checked(bytes)
    {
        TokenKind::Keyword(kw)
    } else {
        TokenKind::Ident { has_escape: false }
    }
}
