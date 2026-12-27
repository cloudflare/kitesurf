// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Syntax Level 3 tokenizer over borrowed source spans. Spans cover the raw
//! token text (sigils, quotes, parens); Dimension carries its unit span too.

use std::borrow::Cow;

use crate::limits::StyleLimits;
use crate::syntax::{Span, Token, TokenKind};

#[inline(always)]
fn off(pos: usize) -> u32 {
    pos.min(u32::MAX as usize) as u32
}

#[inline(always)]
fn is_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

fn is_newline(b: u8) -> bool {
    matches!(b, b'\n' | b'\r' | 0x0c)
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

// Ident continuation bytes: ASCII alphanumerics, '-', '_', and every non-ASCII
// byte (whole UTF-8 sequences pass through).
const IDENT_BYTE: [bool; 256] = {
    let mut table = [false; 256];
    let mut index = 0usize;
    while index < 256 {
        let byte = index as u8;
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' || byte >= 0x80 {
            table[index] = true;
        }
        index += 1;
    }
    table
};

const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
const SPACES: u64 = 0x2020_2020_2020_2020;

/// Per-byte high bit set where a byte of `w` is `>= k`; `w` must be ASCII.
#[inline(always)]
fn byte_ge(w: u64, k: u8) -> u64 {
    (w | HIGH_BITS).wrapping_sub(u64::from_ne_bytes([k; 8])) & HIGH_BITS
}

/// Per-byte high bit set where a byte of `w` lies in `lo..=hi`.
#[inline(always)]
fn byte_range(w: u64, lo: u8, hi: u8) -> u64 {
    byte_ge(w, lo) & !byte_ge(w, hi + 1)
}

/// True when all eight bytes of `w` are ASCII ident bytes: a letter, digit, `-`
/// or `_`. Non-ASCII bytes and escapes fall back to the byte loop.
#[inline(always)]
fn all_ascii_ident(w: u64) -> bool {
    if w & HIGH_BITS != 0 {
        return false;
    }
    // Folding bit 5 maps A-Z onto a-z and leaves every other ASCII byte outside.
    let alpha = byte_range(w | 0x2020_2020_2020_2020, b'a', b'z');
    if alpha == HIGH_BITS {
        return true;
    }
    let rest = byte_range(w, b'0', b'9') | byte_range(w, b'-', b'-') | byte_range(w, b'_', b'_');
    (alpha | rest) == HIGH_BITS
}

#[inline(always)]
fn skip_digits(bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
        pos += 1;
    }
    pos
}

/// Decode the character at `pos`, mapping NUL and non-boundary offsets to U+FFFD.
#[inline(never)]
fn char_at(src: &str, pos: usize) -> (char, usize) {
    match src.as_bytes().get(pos) {
        Some(&0) => ('\u{FFFD}', 1),
        Some(&b) if b < 0x80 => (b as char, 1),
        _ => match src.get(pos..).and_then(|rest| rest.chars().next()) {
            Some(ch) => (ch, ch.len_utf8()),
            None => ('\u{FFFD}', 1),
        },
    }
}

fn token(kind: TokenKind, start: usize, end: usize) -> Token {
    let span = Span::new(off(start), off(end));
    Token { kind, span }
}

/// Consume one whitespace byte at `i`, counting CRLF as a single newline.
fn skip_ws_byte(bytes: &[u8], i: usize) -> usize {
    i + 1 + usize::from(bytes.get(i) == Some(&b'\r') && bytes.get(i + 1) == Some(&b'\n'))
}

/// Token scratch cap: keeps the thread-local buffer bounded (~196 KiB).
const TOKEN_ARENA_CAP: usize = 8192;

/// Tokenize `src` into `out`, reusing its allocation; the bool reports truncation at
/// `limits.max_tokens` (no Eof pushed then).
pub fn tokenize_into(src: &str, limits: &StyleLimits, out: &mut Vec<Token>) -> bool {
    out.clear();
    let bytes = src.as_bytes();
    let (len, max_tokens) = (bytes.len(), limits.max_tokens);
    // Dense CSS averages ~3 bytes per token; reserve() (not reserve_exact)
    // lets one allocation cover growth without realloc cascades.
    let est = (len / 3).min(max_tokens).min(TOKEN_ARENA_CAP);
    if out.capacity() < est {
        out.reserve(est - out.len());
    }
    let mut pos = 0usize;
    let mut count = 0usize;
    loop {
        let Some(&b) = bytes.get(pos) else {
            out.push(token(TokenKind::Eof, pos, pos));
            return false;
        };
        if b == b'/' {
            let next = skip_comments_from(src, bytes, pos);
            if next != pos {
                pos = next;
                continue;
            }
        }
        if count >= max_tokens {
            return true;
        }
        let start = pos;
        let kind = match b {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0c => {
                pos = skip_whitespace_from(bytes, pos);
                TokenKind::Whitespace
            }
            b'(' => take_byte(&mut pos, TokenKind::LParen),
            b')' => take_byte(&mut pos, TokenKind::RParen),
            b'[' => take_byte(&mut pos, TokenKind::LBracket),
            b']' => take_byte(&mut pos, TokenKind::RBracket),
            b'{' => take_byte(&mut pos, TokenKind::LBrace),
            b'}' => take_byte(&mut pos, TokenKind::RBrace),
            b':' => take_byte(&mut pos, TokenKind::Colon),
            b';' => take_byte(&mut pos, TokenKind::Semicolon),
            b',' => take_byte(&mut pos, TokenKind::Comma),
            b'+' | b'.' => {
                let (kind, end) = consume_sign_or_dot(src, bytes, pos, b);
                pos = end;
                kind
            }
            b'0'..=b'9' => {
                let (kind, end) = consume_number_from(src, bytes, pos);
                pos = end;
                kind
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let (kind, end) = consume_ident_like_from(src, bytes, start, pos);
                pos = end;
                kind
            }
            _ if b < 0x80 && !matches!(b, 0 | b'"' | b'\'' | b'#' | b'-' | b'<' | b'@' | b'\\') => {
                take_byte(&mut pos, TokenKind::Delim(b as char))
            }
            _ => {
                let (kind, end) = scan_cold(src, bytes, pos, start, b);
                pos = end;
                kind
            }
        };
        out.push(token(kind, start, pos));
        count += 1;
    }
}

thread_local! {
    static TOKEN_ARENA: std::cell::RefCell<Vec<Token>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Tokenize `src` into a reusable thread-local scratch buffer (re-entrant safe).
pub fn with_tokens<R>(src: &str, limits: &StyleLimits, f: impl FnOnce(&[Token], bool) -> R) -> R {
    TOKEN_ARENA.with(|cell| {
        if let Ok(mut buf) = cell.try_borrow_mut() {
            let truncated = tokenize_into(src, limits, &mut buf);
            let res = f(&buf, truncated);
            buf.clear();
            if buf.capacity() > TOKEN_ARENA_CAP {
                buf.shrink_to(TOKEN_ARENA_CAP);
            }
            return res;
        }
        let mut local = Vec::new();
        let truncated = tokenize_into(src, limits, &mut local);
        f(&local, truncated)
    })
}

/// Tokenize `src`; the bool reports truncation at `limits.max_tokens` (no Eof pushed then).
pub fn tokenize(src: &str, limits: &StyleLimits) -> (Vec<Token>, bool) {
    let mut tokens = Vec::new();
    let truncated = tokenize_into(src, limits, &mut tokens);
    (tokens, truncated)
}

/// Decode CSS escapes in `raw`, borrowing when it has no backslash or NUL.
pub fn unescape_css(raw: &str) -> Cow<'_, str> {
    if !raw.contains('\\') && !raw.contains('\0') {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw.as_bytes().get(i) == Some(&b'\\') {
            i = push_escape(raw, i + 1, &mut out);
        } else {
            let (ch, len) = char_at(raw, i);
            out.push(ch);
            i += len;
        }
    }
    Cow::Owned(out)
}

fn push_escape(raw: &str, i: usize, out: &mut String) -> usize {
    let bytes = raw.as_bytes();
    let Some(&b) = bytes.get(i) else { return i };
    if is_newline(b) {
        return skip_ws_byte(bytes, i);
    }
    if !b.is_ascii_hexdigit() {
        let (ch, len) = char_at(raw, i);
        out.push(ch);
        return i + len;
    }
    let (cp, end) = consume_hex_escape(bytes, i);
    let decoded = char::from_u32(cp);
    out.push(decoded.filter(|&c| c != '\0').unwrap_or('\u{FFFD}'));
    end
}

fn consume_hex_escape(bytes: &[u8], start: usize) -> (u32, usize) {
    let mut cp = 0u32;
    let mut i = start;
    for &b in bytes.iter().skip(start).take(6) {
        let Some(digit) = (b as char).to_digit(16) else {
            break;
        };
        cp = cp * 16 + digit;
        i += 1;
    }
    if bytes.get(i).is_some_and(|&b| is_whitespace(b)) {
        i = skip_ws_byte(bytes, i);
    }
    (cp, i)
}

/// Skip comments starting at `pos`, returning the position after them.
#[cold]
#[inline(never)]
fn skip_comments_from(src: &str, bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos) == Some(&b'/')
        && bytes.get(pos..).is_some_and(|rest| rest.starts_with(b"/*"))
    {
        pos += 2;
        let close = src.get(pos..).unwrap_or("").find("*/");
        pos += close.map_or(bytes.len() - pos, |at| at + 2);
    }
    pos
}

/// Skip whitespace from `pos`, eight plain spaces at a time, then by byte.
#[inline]
fn skip_whitespace_from(bytes: &[u8], mut pos: usize) -> usize {
    let mut rest = bytes.get(pos..).unwrap_or(&[]);
    while let Some((head, tail)) = rest.split_first_chunk::<8>() {
        if u64::from_ne_bytes(*head) != SPACES {
            break;
        }
        pos += 8;
        rest = tail;
    }
    while bytes.get(pos).is_some_and(|&b| is_whitespace(b)) {
        pos += 1;
    }
    pos
}

fn valid_escape_at(bytes: &[u8], pos: usize) -> bool {
    let next = bytes.get(pos + 1);
    bytes.get(pos) == Some(&b'\\') && next.is_some_and(|&b| !is_newline(b))
}

fn starts_ident_at(bytes: &[u8], pos: usize) -> bool {
    let second = bytes.get(pos + 1);
    match bytes.get(pos) {
        Some(&b) if is_ident_start(b) => true,
        Some(&b'-') => {
            let after = second.is_some_and(|&n| is_ident_start(n) || n == b'-');
            after || valid_escape_at(bytes, pos + 1)
        }
        Some(&b'\\') => valid_escape_at(bytes, pos),
        _ => false,
    }
}

fn starts_number_at(bytes: &[u8], pos: usize) -> bool {
    let p = pos + usize::from(matches!(bytes.get(pos), Some(b'+' | b'-')));
    let digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    digit(p) || (bytes.get(p) == Some(&b'.') && digit(p + 1))
}

#[inline(always)]
fn take_byte(pos: &mut usize, kind: TokenKind) -> TokenKind {
    *pos += 1;
    kind
}

/// Consume the escape after a backslash at `pos`: hex digits plus whitespace,
/// or one character.
#[cold]
#[inline(never)]
fn consume_escape_at(src: &str, bytes: &[u8], pos: usize) -> usize {
    if bytes.get(pos).is_some_and(|b| b.is_ascii_hexdigit()) {
        consume_hex_escape(bytes, pos).1
    } else {
        (pos + char_at(src, pos).1).min(bytes.len())
    }
}

/// Scan an ident sequence from `pos`, eight ASCII bytes at a time first.
#[inline]
fn scan_ident_from(src: &str, bytes: &[u8], mut pos: usize) -> usize {
    let mut rest = bytes.get(pos..).unwrap_or(&[]);
    while let Some((head, tail)) = rest.split_first_chunk::<8>() {
        if !all_ascii_ident(u64::from_ne_bytes(*head)) {
            break;
        }
        pos += 8;
        rest = tail;
    }
    while let Some(&b) = bytes.get(pos) {
        if IDENT_BYTE[b as usize] {
            pos += 1;
        } else if b == b'\\' && valid_escape_at(bytes, pos) {
            pos = consume_escape_at(src, bytes, pos + 1);
        } else {
            break;
        }
    }
    pos
}

#[inline]
fn finish_ident_like(src: &str, bytes: &[u8], start: usize, end: usize) -> (TokenKind, usize) {
    if bytes.get(end) != Some(&b'(') {
        return (TokenKind::Ident, end);
    }
    consume_function_from(src, bytes, start, end)
}

#[inline(never)]
fn consume_ident_like_from(
    src: &str,
    bytes: &[u8],
    start: usize,
    pos: usize,
) -> (TokenKind, usize) {
    let end = scan_ident_from(src, bytes, pos);
    finish_ident_like(src, bytes, start, end)
}

/// Classify an ident followed by `(` as a function or a url token.
#[cold]
#[inline(never)]
fn consume_function_from(
    src: &str,
    bytes: &[u8],
    start: usize,
    paren: usize,
) -> (TokenKind, usize) {
    let name = src.get(start..paren).unwrap_or("");
    let is_url = unescape_css(name).eq_ignore_ascii_case("url");
    let after_paren = paren + 1;
    let mut pos = after_paren;
    if is_url {
        pos = skip_whitespace_from(bytes, pos);
    }
    let quoted = matches!(bytes.get(pos), Some(b'"' | b'\''));
    if !is_url || quoted {
        return (TokenKind::Function, after_paren);
    }
    consume_url_from(src, bytes, pos)
}

/// Scan a simple integer literal; return `None` when the tail needs the full
/// numeric scanner.
#[inline]
fn simple_integer(bytes: &[u8], start: usize) -> Option<(TokenKind, usize)> {
    let mut end = start;
    let mut value = 0u32;
    while let Some(&d) = bytes.get(end) {
        if !d.is_ascii_digit() {
            break;
        }
        if end - start < 9 {
            value = value * 10 + u32::from(d - b'0');
        }
        end += 1;
    }
    if end - start > 9 || value > (1 << 24) {
        return None;
    }
    if matches!(bytes.get(end), Some(b'.' | b'%')) || starts_ident_at(bytes, end) {
        return None;
    }
    let kind = TokenKind::Number {
        value: value as f32,
        is_int: true,
    };
    Some((kind, end))
}

/// Consume a digit-led token: the integer fast path, else the numeric scanner.
#[inline(never)]
fn consume_number_from(src: &str, bytes: &[u8], pos: usize) -> (TokenKind, usize) {
    match simple_integer(bytes, pos) {
        Some(found) => found,
        None => consume_numeric_from(src, bytes, pos),
    }
}

/// Consume `+` or `.`: a number when one starts here, else a delim.
#[inline(never)]
fn consume_sign_or_dot(src: &str, bytes: &[u8], pos: usize, b: u8) -> (TokenKind, usize) {
    if starts_number_at(bytes, pos) {
        return consume_numeric_from(src, bytes, pos);
    }
    (TokenKind::Delim(b as char), pos + 1)
}

#[cold]
#[inline(never)]
fn scan_cold(src: &str, bytes: &[u8], pos: usize, start: usize, b: u8) -> (TokenKind, usize) {
    match b {
        b'"' | b'\'' => consume_string_from(src, bytes, pos, b),
        b'#' => consume_hash_from(src, bytes, pos),
        b'-' if starts_number_at(bytes, pos) => consume_numeric_from(src, bytes, pos),
        b'-' if bytes
            .get(pos..)
            .is_some_and(|rest| rest.starts_with(b"-->")) =>
        {
            (TokenKind::Cdc, pos + 3)
        }
        b'-' if starts_ident_at(bytes, pos) => consume_ident_like_from(src, bytes, start, pos),
        b'<' if bytes
            .get(pos..)
            .is_some_and(|rest| rest.starts_with(b"<!--")) =>
        {
            (TokenKind::Cdo, pos + 4)
        }
        b'@' if starts_ident_at(bytes, pos + 1) => {
            (TokenKind::AtKeyword, scan_ident_from(src, bytes, pos + 1))
        }
        b'\\' if starts_ident_at(bytes, pos) => consume_ident_like_from(src, bytes, start, pos),
        b if b >= 0x80 => consume_ident_like_from(src, bytes, start, pos),
        b'-' | b'<' | b'@' | b'\\' => (TokenKind::Delim(b as char), pos + 1),
        _ => {
            let (ch, len) = char_at(src, start);
            (TokenKind::Delim(ch), (start + len).min(bytes.len()))
        }
    }
}

#[cold]
#[inline(never)]
fn consume_hash_from(src: &str, bytes: &[u8], pos: usize) -> (TokenKind, usize) {
    let name_start = pos + 1;
    let is_id = starts_ident_at(bytes, name_start);
    let named = is_id
        || matches!(bytes.get(name_start), Some(&b) if IDENT_BYTE[b as usize])
        || valid_escape_at(bytes, name_start);
    if !named {
        return (TokenKind::Delim('#'), pos + 1);
    }
    (
        TokenKind::Hash { is_id },
        scan_ident_from(src, bytes, name_start),
    )
}

#[cold]
#[inline(never)]
fn consume_string_from(src: &str, bytes: &[u8], pos: usize, quote: u8) -> (TokenKind, usize) {
    let mut pos = pos + 1;
    while let Some(&b) = bytes.get(pos) {
        if b == quote {
            return (TokenKind::String, pos + 1);
        }
        if is_newline(b) {
            return (TokenKind::BadString, pos);
        }
        if b != b'\\' {
            pos = (pos + char_at(src, pos).1).min(bytes.len());
            continue;
        }
        pos += 1;
        match bytes.get(pos) {
            None => return (TokenKind::String, pos),
            Some(&n) if is_newline(n) => pos = skip_ws_byte(bytes, pos),
            Some(_) => pos = consume_escape_at(src, bytes, pos),
        }
    }
    (TokenKind::String, pos)
}

#[inline(never)]
fn consume_numeric_from(src: &str, bytes: &[u8], start: usize) -> (TokenKind, usize) {
    let mut pos = start + usize::from(matches!(bytes.get(start), Some(b'+' | b'-')));
    pos = skip_digits(bytes, pos);
    let dot = bytes.get(pos) == Some(&b'.') && matches!(bytes.get(pos + 1), Some(b'0'..=b'9'));
    if dot {
        pos = skip_digits(bytes, pos + 1);
    }
    let sign = matches!(bytes.get(pos + 1), Some(b'+' | b'-'));
    let exp = matches!(bytes.get(pos), Some(b'e' | b'E'))
        && matches!(bytes.get(pos + 1 + usize::from(sign)), Some(b'0'..=b'9'));
    if exp {
        pos = skip_digits(bytes, pos + 1 + usize::from(sign));
    }
    let is_int = !dot && !exp;
    let raw = src.get(start..pos).unwrap_or("");
    let value = crate::ascii::parse_css_f32(raw).unwrap_or(0.0);
    if bytes.get(pos) == Some(&b'%') {
        return (TokenKind::Percentage(value), pos + 1);
    }
    if !starts_ident_at(bytes, pos) {
        return (TokenKind::Number { value, is_int }, pos);
    }
    let unit_start = off(pos);
    let unit_end_pos = scan_ident_from(src, bytes, pos);
    let unit_end = off(unit_end_pos);
    let kind = TokenKind::Dimension {
        value,
        unit_start,
        unit_end,
    };
    (kind, unit_end_pos)
}

#[cold]
#[inline(never)]
fn consume_url_from(src: &str, bytes: &[u8], mut pos: usize) -> (TokenKind, usize) {
    let mut bad = false;
    while let Some(&b) = bytes.get(pos) {
        if b == b')' {
            pos += 1;
            break;
        }
        if b == b'\\' && valid_escape_at(bytes, pos) {
            pos = consume_escape_at(src, bytes, pos + 1);
        } else if is_whitespace(b) {
            pos = skip_whitespace_from(bytes, pos);
            bad = bad || !matches!(bytes.get(pos), None | Some(b')'));
        } else {
            bad = bad || b < 0x20 || matches!(b, b'\\' | b'"' | b'\'' | b'(' | 0x7f);
            pos = (pos + char_at(src, pos).1).min(bytes.len());
        }
    }
    if bad {
        return (TokenKind::BadUrl, pos);
    }
    (TokenKind::Url, pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<TokenKind> {
        let (tokens, truncated) = tokenize(src, &StyleLimits::default());
        assert!(!truncated);
        tokens.iter().map(|t| t.kind).collect()
    }

    fn limits(max_tokens: usize) -> StyleLimits {
        StyleLimits {
            max_tokens,
            ..StyleLimits::default()
        }
    }

    #[test]
    fn unescapes_escapes_and_nul() {
        assert_eq!(unescape_css("a\\62 c"), "abc");
        assert_eq!(unescape_css("\\x"), "x");
        assert_eq!(unescape_css("a\\\r\nb"), "ab");
        assert_eq!(unescape_css("\\0"), "\u{FFFD}");
        assert_eq!(unescape_css("\\d800"), "\u{FFFD}");
        assert_eq!(unescape_css("\\110000"), "\u{FFFD}");
        assert_eq!(unescape_css("a\0b"), "a\u{FFFD}b");
        assert!(matches!(unescape_css("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn tokenizes_strings() {
        assert_eq!(kinds("\"a\\\nb\""), vec![TokenKind::String, TokenKind::Eof]);
        assert_eq!(kinds("'a\n")[0], TokenKind::BadString);
    }

    #[test]
    fn tokenizes_numbers_dimensions_percentages() {
        let toks = kinds("10px 50% -1.5e2 .5");
        assert_eq!(toks.len(), 8);
        assert_eq!(toks[2], TokenKind::Percentage(50.0));
        assert!(matches!(
            toks[0],
            TokenKind::Dimension { value, unit_start: 2, unit_end: 4 } if value == 10.0
        ));
        assert!(matches!(toks[4], TokenKind::Number { value, .. } if value == -150.0));
        assert!(matches!(toks[4], TokenKind::Number { is_int: false, .. }));
        assert!(matches!(toks[6], TokenKind::Number { value, .. } if value == 0.5));
    }

    #[test]
    fn skips_comments_including_unclosed() {
        assert_eq!(
            kinds("a/*x*/b"),
            vec![TokenKind::Ident, TokenKind::Ident, TokenKind::Eof]
        );
        assert_eq!(kinds("a /* b")[2], TokenKind::Eof);
    }

    #[test]
    fn tokenizes_urls() {
        assert_eq!(kinds("url(a.png)"), vec![TokenKind::Url, TokenKind::Eof]);
        assert_eq!(kinds("url(a b)"), vec![TokenKind::BadUrl, TokenKind::Eof]);
        let quoted = kinds("url(\"a b\")");
        assert_eq!(quoted[0], TokenKind::Function);
        assert_eq!(quoted[1], TokenKind::String);
    }

    #[test]
    fn tokenizes_hash_at_cdo_cdc() {
        let hash = kinds("#id #1");
        assert!(matches!(hash[0], TokenKind::Hash { is_id: true }));
        assert!(matches!(hash[2], TokenKind::Hash { is_id: false }));
        assert_eq!(kinds("#"), vec![TokenKind::Delim('#'), TokenKind::Eof]);
        assert_eq!(kinds("# { }").len(), 6);
        let cdo = kinds("<!-- -->");
        assert_eq!(cdo[0], TokenKind::Cdo);
        assert_eq!(cdo[2], TokenKind::Cdc);
        assert_eq!(kinds("@media")[0], TokenKind::AtKeyword);
    }

    #[test]
    fn scans_ident_escapes_and_non_ascii() {
        assert_eq!(kinds("a-b_c9"), vec![TokenKind::Ident, TokenKind::Eof]);
        assert_eq!(kinds("\u{e9}-x"), vec![TokenKind::Ident, TokenKind::Eof]);
        assert_eq!(kinds("a\\-b"), vec![TokenKind::Ident, TokenKind::Eof]);
        let tail = kinds("a\\");
        assert_eq!(tail[0], TokenKind::Ident);
        assert_eq!(tail[1], TokenKind::Delim('\\'));
    }

    #[test]
    fn reuses_the_token_buffer() {
        let defaults = StyleLimits::default();
        let (expected, _) = tokenize("a b", &defaults);
        let mut buf = Vec::new();
        assert!(!tokenize_into("a b", &defaults, &mut buf));
        assert_eq!(buf, expected);
        assert!(!tokenize_into("a b c", &defaults, &mut buf));
        assert_eq!(buf.len(), 6);
        assert!(!tokenize_into("x", &defaults, &mut buf));
        assert_eq!(buf.len(), 2);
        assert_eq!(buf[0].span, Span::new(0, 1));
        let (capped, truncated) = tokenize("a b", &limits(1));
        assert!(truncated);
        assert!(tokenize_into("a b", &limits(1), &mut buf));
        assert_eq!(buf, capped);
        assert!(!tokenize_into("", &defaults, &mut buf));
        assert_eq!(buf.len(), 1);
    }

    #[test]
    fn stops_at_max_tokens() {
        let (tokens, truncated) = tokenize("a b", &limits(1));
        assert!(truncated);
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].span, Span::new(0, 1));
        let (ok, truncated) = tokenize("a", &limits(2));
        assert!(!truncated);
        assert_eq!(ok.len(), 2);
    }

    #[test]
    fn swar_fast_paths_match_the_byte_loop() {
        let ident = "background-color";
        assert_eq!(kinds(ident), vec![TokenKind::Ident, TokenKind::Eof]);
        let long = "a-very-long-ident_name9";
        assert_eq!(kinds(long), vec![TokenKind::Ident, TokenKind::Eof]);
        let non_ascii = "abcd\u{e9}fgh";
        assert_eq!(kinds(non_ascii), vec![TokenKind::Ident, TokenKind::Eof]);
        let (tokens, _) = tokenize("        a", &StyleLimits::default());
        assert_eq!(tokens[0].kind, TokenKind::Whitespace);
        assert_eq!(tokens[0].span, Span::new(0, 8));
        assert_eq!(tokens[1].span, Span::new(8, 9));
    }
}
