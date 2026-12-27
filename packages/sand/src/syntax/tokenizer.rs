// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Syntax Level 3 tokenizer over borrowed source spans. Spans cover the raw
//! token text (sigils, quotes, parens); Dimension carries its unit span too.

use std::borrow::Cow;

use crate::limits::StyleLimits;
use crate::syntax::{Span, Token, TokenKind};

fn off(pos: usize) -> u32 {
    pos.min(u32::MAX as usize) as u32
}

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
#[inline]
fn byte_ge(w: u64, k: u8) -> u64 {
    (w | HIGH_BITS).wrapping_sub(u64::from_ne_bytes([k; 8])) & HIGH_BITS
}

/// Per-byte high bit set where a byte of `w` lies in `lo..=hi`.
#[inline]
fn byte_range(w: u64, lo: u8, hi: u8) -> u64 {
    byte_ge(w, lo) & !byte_ge(w, hi + 1)
}

/// True when all eight bytes of `w` are ASCII ident bytes: a letter, digit, `-`
/// or `_`. Non-ASCII bytes and escapes fall back to the byte loop.
#[inline]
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

/// Tokenize `src` into `out`, reusing its allocation; the bool reports truncation at
/// `limits.max_tokens` (no Eof pushed then).
pub fn tokenize_into(src: &str, limits: &StyleLimits, out: &mut Vec<Token>) -> bool {
    out.clear();
    let (len, max_tokens) = (src.len(), limits.max_tokens);
    // Dense CSS averages ~3 bytes per token; reserve() (not reserve_exact)
    // lets one allocation cover growth without realloc cascades.
    let est = (len / 3).min(max_tokens).min(16384);
    if out.capacity() < est {
        out.reserve(est - out.len());
    }
    let mut scanner = Scanner::new(src);
    loop {
        if scanner.bytes.get(scanner.pos) == Some(&b'/') {
            scanner.skip_comments();
        }
        if scanner.pos >= len {
            out.push(token(TokenKind::Eof, scanner.pos, scanner.pos));
            return false;
        }
        if out.len() >= max_tokens {
            return true;
        }
        let start = scanner.pos;
        let b = scanner.bytes.get(start).copied().unwrap_or(0);
        let kind = match b {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0c => {
                scanner.skip_whitespace();
                TokenKind::Whitespace
            }
            b'(' => scanner.take(1, TokenKind::LParen),
            b')' => scanner.take(1, TokenKind::RParen),
            b'[' => scanner.take(1, TokenKind::LBracket),
            b']' => scanner.take(1, TokenKind::RBracket),
            b'{' => scanner.take(1, TokenKind::LBrace),
            b'}' => scanner.take(1, TokenKind::RBrace),
            b':' => scanner.take(1, TokenKind::Colon),
            b';' => scanner.take(1, TokenKind::Semicolon),
            b',' => scanner.take(1, TokenKind::Comma),
            b'+' | b'.' => {
                if scanner.starts_number_at(start) {
                    scanner.consume_numeric()
                } else {
                    scanner.take(1, TokenKind::Delim(b as char))
                }
            }
            b'0'..=b'9' => scanner.consume_numeric(),
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => scanner.consume_ident_like(start),
            _ if b < 0x80 && !matches!(b, 0 | b'"' | b'\'' | b'#' | b'-' | b'<' | b'@' | b'\\') => {
                scanner.take(1, TokenKind::Delim(b as char))
            }
            _ => scanner.scan_cold(start, b),
        };
        out.push(token(kind, start, scanner.pos));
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
            if buf.capacity() > 4096 {
                buf.shrink_to(4096);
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

struct Scanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn new(src: &'a str) -> Self {
        let bytes = src.as_bytes();
        Self { src, bytes, pos: 0 }
    }

    fn peek(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn starts_with(&self, prefix: &[u8]) -> bool {
        self.bytes.get(self.pos..self.pos + prefix.len()) == Some(prefix)
    }

    fn advance_char(&mut self) {
        self.pos = (self.pos + char_at(self.src, self.pos).1).min(self.bytes.len());
    }

    fn take(&mut self, n: usize, kind: TokenKind) -> TokenKind {
        self.pos += n;
        kind
    }

    #[inline(never)]
    fn skip_whitespace(&mut self) {
        let bytes = self.bytes;
        let mut pos = self.pos;
        // Skip eight plain spaces at a time; other whitespace uses the byte loop.
        for chunk in bytes.get(pos..).unwrap_or(&[]).chunks_exact(8) {
            let Ok(word) = <[u8; 8]>::try_from(chunk) else {
                break;
            };
            if u64::from_ne_bytes(word) != SPACES {
                break;
            }
            pos += 8;
        }
        while bytes.get(pos).is_some_and(|&b| is_whitespace(b)) {
            pos += 1;
        }
        self.pos = pos;
    }

    #[cold]
    #[inline(never)]
    fn skip_comments(&mut self) {
        while self.bytes.get(self.pos) == Some(&b'/') && self.starts_with(b"/*") {
            self.pos += 2;
            let close = self.src.get(self.pos..).unwrap_or("").find("*/");
            self.pos += close.map_or(self.bytes.len() - self.pos, |at| at + 2);
        }
    }

    fn valid_escape_at(&self, pos: usize) -> bool {
        let next = self.bytes.get(pos + 1);
        self.bytes.get(pos) == Some(&b'\\') && next.is_some_and(|&b| !is_newline(b))
    }

    fn starts_ident_at(&self, pos: usize) -> bool {
        let second = self.bytes.get(pos + 1);
        match self.bytes.get(pos) {
            Some(&b) if is_ident_start(b) => true,
            Some(&b'-') => {
                let after = second.is_some_and(|&n| is_ident_start(n) || n == b'-');
                after || self.valid_escape_at(pos + 1)
            }
            Some(&b'\\') => self.valid_escape_at(pos),
            _ => false,
        }
    }

    fn starts_number_at(&self, pos: usize) -> bool {
        let p = pos + usize::from(matches!(self.bytes.get(pos), Some(b'+' | b'-')));
        let digit = |i: usize| self.bytes.get(i).is_some_and(u8::is_ascii_digit);
        digit(p) || (self.bytes.get(p) == Some(&b'.') && digit(p + 1))
    }

    #[cold]
    #[inline(never)]
    fn scan_cold(&mut self, start: usize, b: u8) -> TokenKind {
        match b {
            b'"' | b'\'' => self.consume_string(b),
            b'#' => self.consume_hash(),
            b'-' if self.starts_number_at(self.pos) => self.consume_numeric(),
            b'-' if self.starts_with(b"-->") => self.take(3, TokenKind::Cdc),
            b'-' if self.starts_ident_at(self.pos) => self.consume_ident_like(start),
            b'<' if self.starts_with(b"<!--") => self.take(4, TokenKind::Cdo),
            b'@' if self.starts_ident_at(self.pos + 1) => {
                self.pos += 1;
                self.consume_ident_sequence();
                TokenKind::AtKeyword
            }
            b'\\' if self.starts_ident_at(self.pos) => self.consume_ident_like(start),
            b if b >= 0x80 => self.consume_ident_like(start),
            b'-' | b'<' | b'@' | b'\\' => self.take(1, TokenKind::Delim(b as char)),
            _ => {
                let (ch, len) = char_at(self.src, start);
                self.pos = (start + len).min(self.bytes.len());
                TokenKind::Delim(ch)
            }
        }
    }

    #[inline(never)]
    fn consume_ident_sequence(&mut self) {
        let bytes = self.bytes;
        let mut pos = self.pos;
        // Skip eight ASCII ident bytes at a time; escapes, non-ASCII bytes and
        // the tail fall through to the byte loop below.
        for chunk in bytes.get(pos..).unwrap_or(&[]).chunks_exact(8) {
            let Ok(word) = <[u8; 8]>::try_from(chunk) else {
                break;
            };
            if !all_ascii_ident(u64::from_ne_bytes(word)) {
                break;
            }
            pos += 8;
        }
        while let Some(&b) = bytes.get(pos) {
            if IDENT_BYTE[b as usize] {
                pos += 1;
            } else if b == b'\\' && self.bytes.get(pos + 1).is_some_and(|&n| !is_newline(n)) {
                self.pos = pos + 1;
                self.consume_escape();
                pos = self.pos;
            } else {
                break;
            }
        }
        self.pos = pos;
    }

    /// Consume the escape after a backslash: hex digits plus whitespace, or one character.
    #[cold]
    #[inline(never)]
    fn consume_escape(&mut self) {
        if self.peek(0).is_some_and(|b| b.is_ascii_hexdigit()) {
            self.pos = consume_hex_escape(self.bytes, self.pos).1;
        } else {
            self.advance_char();
        }
    }

    #[inline(never)]
    fn consume_ident_like(&mut self, start: usize) -> TokenKind {
        self.consume_ident_sequence();
        if self.peek(0) != Some(b'(') {
            return TokenKind::Ident;
        }
        let name = self.src.get(start..self.pos).unwrap_or("");
        let is_url = unescape_css(name).eq_ignore_ascii_case("url");
        self.pos += 1;
        let after_paren = self.pos;
        if is_url {
            self.skip_whitespace();
        }
        let quoted = matches!(self.peek(0), Some(b'"' | b'\''));
        if !is_url || quoted {
            self.pos = after_paren;
            return TokenKind::Function;
        }
        self.consume_url()
    }

    #[cold]
    #[inline(never)]
    fn consume_hash(&mut self) -> TokenKind {
        let name_start = self.pos + 1;
        let is_id = self.starts_ident_at(name_start);
        let named = is_id
            || matches!(self.bytes.get(name_start), Some(&b) if IDENT_BYTE[b as usize])
            || self.valid_escape_at(name_start);
        if !named {
            self.pos += 1;
            return TokenKind::Delim('#');
        }
        self.pos = name_start;
        self.consume_ident_sequence();
        TokenKind::Hash { is_id }
    }

    #[cold]
    #[inline(never)]
    fn consume_string(&mut self, quote: u8) -> TokenKind {
        self.pos += 1;
        while let Some(b) = self.peek(0) {
            if b == quote {
                self.pos += 1;
                return TokenKind::String;
            }
            if is_newline(b) {
                return TokenKind::BadString;
            }
            if b != b'\\' {
                self.advance_char();
                continue;
            }
            self.pos += 1;
            match self.peek(0) {
                None => return TokenKind::String,
                Some(n) if is_newline(n) => self.pos = skip_ws_byte(self.bytes, self.pos),
                Some(_) => self.consume_escape(),
            }
        }
        TokenKind::String
    }

    #[inline(never)]
    fn consume_numeric(&mut self) -> TokenKind {
        let start = self.pos;
        let bytes = self.bytes;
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
        self.pos = pos;
        let is_int = !dot && !exp;
        let raw = self.src.get(start..pos).unwrap_or("");
        let value = raw.parse::<f32>().unwrap_or(0.0);
        if bytes.get(pos) == Some(&b'%') {
            self.pos = pos + 1;
            return TokenKind::Percentage(value);
        }
        if !self.starts_ident_at(pos) {
            return TokenKind::Number { value, is_int };
        }
        let unit_start = off(pos);
        self.consume_ident_sequence();
        let unit_end = off(self.pos);
        TokenKind::Dimension {
            value,
            unit_start,
            unit_end,
        }
    }

    #[cold]
    #[inline(never)]
    fn consume_url(&mut self) -> TokenKind {
        let mut bad = false;
        while let Some(b) = self.peek(0) {
            if b == b')' {
                self.pos += 1;
                break;
            }
            if b == b'\\' && self.valid_escape_at(self.pos) {
                self.pos += 1;
                self.consume_escape();
            } else if is_whitespace(b) {
                self.skip_whitespace();
                bad = bad || !matches!(self.peek(0), None | Some(b')'));
            } else {
                bad = bad || b < 0x20 || matches!(b, b'\\' | b'"' | b'\'' | b'(' | 0x7f);
                self.advance_char();
            }
        }
        if bad {
            return TokenKind::BadUrl;
        }
        TokenKind::Url
    }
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
