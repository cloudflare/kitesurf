// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shader lexer and token cursor.
//! Covers the GLSL ES 1.00 and 3.00 token sets, including hex integers, float exponents,
//! `u` suffixes, and the ES 3.00 bitwise and shift operators. Comments are skipped here so the
//! preprocessor can hand the lexer plain text.

/// Identifiers up to this length are stored inline in the token, so lexing allocates nothing
/// for the short names most shaders use and `Tok` stays 24 bytes.
const IDENT_INLINE_MAX: usize = 15;

/// A GLSL identifier, stored inline when short and on the heap otherwise.
#[derive(Clone)]
pub enum Ident {
    Inline {
        len: u8,
        bytes: [u8; IDENT_INLINE_MAX],
    },
    Heap(Box<str>),
}

impl Ident {
    /// Builds an identifier from a slice the lexer already classified as identifier bytes.
    fn from_lexed(s: &str) -> Self {
        let bytes = s.as_bytes();
        if bytes.len() <= IDENT_INLINE_MAX {
            let mut buf = [0u8; IDENT_INLINE_MAX];
            buf[..bytes.len()].copy_from_slice(bytes);
            Ident::Inline {
                len: bytes.len() as u8,
                bytes: buf,
            }
        } else {
            Ident::Heap(s.into())
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Ident::Inline { len, bytes } => {
                std::str::from_utf8(&bytes[..usize::from(*len)]).unwrap_or("")
            }
            Ident::Heap(s) => s,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Ident::Inline { len, bytes } => &bytes[..usize::from(*len)],
            Ident::Heap(s) => s.as_bytes(),
        }
    }

    pub fn into_string(self) -> String {
        match self {
            Ident::Inline { .. } => self.as_str().to_string(),
            Ident::Heap(s) => s.into_string(),
        }
    }
}

impl From<&str> for Ident {
    fn from(s: &str) -> Self {
        Ident::from_lexed(s)
    }
}

impl std::ops::Deref for Ident {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for Ident {
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<str> for Ident {
    fn eq(&self, other: &str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<&str> for Ident {
    fn eq(&self, other: &&str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl std::fmt::Display for Ident {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::fmt::Debug for Ident {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_str(), f)
    }
}

const _: () = assert!(std::mem::size_of::<Ident>() <= 24);

/// One GLSL token.
#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(Ident),
    /// An integer literal: no `.`, exponent or `f` suffix.
    Int(i64),
    Float(f32),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semi,
    Colon,
    Dot,
    Question,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    PlusPlus,
    MinusMinus,
    Eq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    XorXor,
    Bang,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    Eof,
}

/// Tokens with the 1-based source line of each, ending in `Tok::Eof`.
#[derive(Default, Clone)]
pub struct Tokens {
    pub toks: Vec<Tok>,
    pub lines: Vec<u32>,
}

impl Tokens {
    pub fn push(&mut self, tok: Tok, line: u32) {
        self.toks.push(tok);
        self.lines.push(line);
    }
}

const C_WS: u8 = 1 << 0;
const C_NL: u8 = 1 << 1;
const C_IDENT_START: u8 = 1 << 2;
const C_IDENT: u8 = 1 << 3;
const C_DIGIT: u8 = 1 << 4;

const fn byte_classes() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let b = i as u8;
        let mut class = 0u8;
        if b == b' ' || b == b'\t' || b == b'\n' || b == b'\r' || b == b'\x0c' {
            class |= C_WS;
        }
        if b == b'\n' {
            class |= C_NL;
        }
        if (b >= b'a' && b <= b'z') || (b >= b'A' && b <= b'Z') || b == b'_' {
            class |= C_IDENT_START | C_IDENT;
        }
        if b >= b'0' && b <= b'9' {
            class |= C_IDENT | C_DIGIT;
        }
        table[i] = class;
        i += 1;
    }
    table
}

const fn hex_values() -> [u8; 256] {
    let mut table = [0xffu8; 256];
    let mut i = 0;
    while i < 10 {
        table[b'0' as usize + i] = i as u8;
        i += 1;
    }
    let mut i = 0;
    while i < 6 {
        table[b'a' as usize + i] = 10 + i as u8;
        table[b'A' as usize + i] = 10 + i as u8;
        i += 1;
    }
    table
}

static BYTE_CLASSES: [u8; 256] = byte_classes();
static HEX_VALUES: [u8; 256] = hex_values();

/// Lexes a whole source, appending a closing `Tok::Eof`.
pub fn lex(src: &str) -> Result<Tokens, String> {
    let mut out = Tokens::default();
    lex_into(src, 1, &mut out)?;
    let line = out.lines.last().copied().unwrap_or(1);
    out.push(Tok::Eof, line);
    Ok(out)
}

/// Appends the tokens of `src`, whose first line is `first_line`, without a closing `Eof`.
pub fn lex_into(src: &str, first_line: u32, out: &mut Tokens) -> Result<(), String> {
    lex_impl(src, first_line, out, false)
}

/// Appends the tokens of `src` while skipping lines that start with `#`. The caller must have
/// validated that every such line is an ignored directive; line numbers stay unchanged.
pub fn lex_into_stripping_directives(
    src: &str,
    first_line: u32,
    out: &mut Tokens,
) -> Result<(), String> {
    lex_impl(src, first_line, out, true)
}

#[optimize(size)]
fn lex_impl(
    src: &str,
    first_line: u32,
    out: &mut Tokens,
    strip_directives: bool,
) -> Result<(), String> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut line = first_line;
    let mut at_line_start = true;
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        let class = BYTE_CLASSES[b as usize];
        if class & C_WS != 0 {
            if class & C_NL != 0 {
                line += 1;
                at_line_start = true;
            }
            i += 1;
            continue;
        }
        if strip_directives && at_line_start && b == b'#' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        at_line_start = false;
        if class & C_IDENT_START != 0 {
            let start = i;
            i += 1;
            while i < len && BYTE_CLASSES[bytes[i] as usize] & C_IDENT != 0 {
                i += 1;
            }
            out.push(Tok::Ident(Ident::from_lexed(&src[start..i])), line);
            continue;
        }
        if class & C_DIGIT != 0 {
            let (tok, consumed) = lex_number(&src[i..]).map_err(|e| format!("line {line}: {e}"))?;
            out.push(tok, line);
            i += consumed;
            continue;
        }
        let next = bytes.get(i + 1).copied().unwrap_or(0);
        if b == b'/' {
            if next == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if next == b'*' {
                let start_line = line;
                i += 2;
                let mut closed = false;
                while i < len {
                    let c = bytes[i];
                    if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        i += 2;
                        closed = true;
                        break;
                    }
                    line += u32::from(c == b'\n');
                    i += 1;
                }
                if !closed {
                    return Err(format!("line {start_line}: unterminated block comment"));
                }
                continue;
            }
        }
        if b == b'.' && BYTE_CLASSES[next as usize] & C_DIGIT != 0 {
            let (tok, consumed) = lex_number(&src[i..]).map_err(|e| format!("line {line}: {e}"))?;
            out.push(tok, line);
            i += consumed;
            continue;
        }
        let (tok, consumed) = match b {
            b'<' => match next {
                b'<' => {
                    let third = bytes.get(i + 2).copied().unwrap_or(0);
                    if third == b'=' {
                        (Tok::ShlEq, 3)
                    } else {
                        (Tok::Shl, 2)
                    }
                }
                b'=' => (Tok::Le, 2),
                _ => (Tok::Lt, 1),
            },
            b'>' => match next {
                b'>' => {
                    let third = bytes.get(i + 2).copied().unwrap_or(0);
                    if third == b'=' {
                        (Tok::ShrEq, 3)
                    } else {
                        (Tok::Shr, 2)
                    }
                }
                b'=' => (Tok::Ge, 2),
                _ => (Tok::Gt, 1),
            },
            b'=' => {
                if next == b'=' {
                    (Tok::EqEq, 2)
                } else {
                    (Tok::Eq, 1)
                }
            }
            b'!' => {
                if next == b'=' {
                    (Tok::NotEq, 2)
                } else {
                    (Tok::Bang, 1)
                }
            }
            b'&' => match next {
                b'&' => (Tok::AndAnd, 2),
                b'=' => (Tok::AmpEq, 2),
                _ => (Tok::Amp, 1),
            },
            b'|' => match next {
                b'|' => (Tok::OrOr, 2),
                b'=' => (Tok::PipeEq, 2),
                _ => (Tok::Pipe, 1),
            },
            b'^' => match next {
                b'^' => (Tok::XorXor, 2),
                b'=' => (Tok::CaretEq, 2),
                _ => (Tok::Caret, 1),
            },
            b'+' => match next {
                b'=' => (Tok::PlusEq, 2),
                b'+' => (Tok::PlusPlus, 2),
                _ => (Tok::Plus, 1),
            },
            b'-' => match next {
                b'=' => (Tok::MinusEq, 2),
                b'-' => (Tok::MinusMinus, 2),
                _ => (Tok::Minus, 1),
            },
            b'*' => {
                if next == b'=' {
                    (Tok::StarEq, 2)
                } else {
                    (Tok::Star, 1)
                }
            }
            b'/' => {
                if next == b'=' {
                    (Tok::SlashEq, 2)
                } else {
                    (Tok::Slash, 1)
                }
            }
            b'%' => {
                if next == b'=' {
                    (Tok::PercentEq, 2)
                } else {
                    (Tok::Percent, 1)
                }
            }
            b'(' => (Tok::LParen, 1),
            b')' => (Tok::RParen, 1),
            b'{' => (Tok::LBrace, 1),
            b'}' => (Tok::RBrace, 1),
            b'[' => (Tok::LBracket, 1),
            b']' => (Tok::RBracket, 1),
            b',' => (Tok::Comma, 1),
            b';' => (Tok::Semi, 1),
            b':' => (Tok::Colon, 1),
            b'.' => (Tok::Dot, 1),
            b'?' => (Tok::Question, 1),
            b'~' => (Tok::Tilde, 1),
            _ => return Err(format!("line {line}: unexpected character '{}'", b as char)),
        };
        out.push(tok, line);
        i += consumed;
    }
    Ok(())
}

/// Lexes the number at the start of `s`: decimal, `0x` hex or `0[0-7]+` octal integers, and
/// floats with an optional exponent. Strips the `u`/`U` suffix; `f`/`F` is rejected by ES 3.00.
fn lex_number(s: &str) -> Result<(Tok, usize), String> {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'0' && (bytes[1] | 0x20) == b'x' {
        let mut end = 2;
        let mut value: i64 = 0;
        let mut overflow = false;
        while end < bytes.len() {
            let digit = HEX_VALUES[bytes[end] as usize];
            if digit == 0xff {
                break;
            }
            if !overflow {
                match value
                    .checked_mul(16)
                    .and_then(|v| v.checked_add(i64::from(digit)))
                {
                    Some(v) => value = v,
                    None => overflow = true,
                }
            }
            end += 1;
        }
        if end == 2 {
            return Err(format!("invalid number: {}", &s[..2]));
        }
        if overflow {
            return Err(format!("invalid number: {}", &s[..end]));
        }
        let suffix = usize::from(matches!(bytes.get(end), Some(b'u' | b'U')));
        return Ok((Tok::Int(value), end + suffix));
    }
    let mut i = 0;
    let mut is_float = false;
    while i < bytes.len() {
        let b = bytes[i];
        if BYTE_CLASSES[b as usize] & C_DIGIT != 0 {
            i += 1;
        } else if b == b'.' {
            is_float = true;
            i += 1;
        } else {
            break;
        }
    }
    let mut has_exponent = false;
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        has_exponent = true;
        is_float = true;
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let digits = i;
        while i < bytes.len() && BYTE_CLASSES[bytes[i] as usize] & C_DIGIT != 0 {
            i += 1;
        }
        if i == digits {
            return Err(format!("invalid number: {}", &s[..i]));
        }
    }
    let text = &s[..i];
    let invalid = || format!("invalid number: {text}");
    let is_f_suffix = matches!(bytes.get(i), Some(b'f' | b'F'));
    if is_f_suffix && !is_float {
        return Err(format!("invalid number: {}", &s[..=i]));
    }
    if is_float {
        let value = if has_exponent {
            text.parse::<f32>().map_err(|_| invalid())?
        } else {
            match simple_float(text) {
                Some(v) => v,
                None => text.parse::<f32>().map_err(|_| invalid())?,
            }
        };
        return Ok((Tok::Float(value), i + usize::from(is_f_suffix)));
    }
    let is_u_suffix = matches!(bytes.get(i), Some(b'u' | b'U'));
    Ok((
        lex_int(text).ok_or_else(invalid)?,
        i + usize::from(is_u_suffix),
    ))
}

/// Parses decimal integers whose fractional part is zero and integer part fits in 2^24,
/// where the value is exact in `f32` and matches `str::parse`.
fn simple_float(text: &str) -> Option<f32> {
    let bytes = text.as_bytes();
    let mut value = 0u32;
    let mut seen_dot = false;
    let mut seen_digit = false;
    for &b in bytes {
        if b == b'.' {
            if seen_dot {
                return None;
            }
            seen_dot = true;
            continue;
        }
        if !b.is_ascii_digit() {
            return None;
        }
        seen_digit = true;
        if seen_dot {
            if b != b'0' {
                return None;
            }
        } else {
            value = value.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
            if value > 1 << 24 {
                return None;
            }
        }
    }
    seen_digit.then_some(value as f32)
}

/// Parses an integer literal: a leading `0` with more digits means octal (`077` is `63`).
fn lex_int(text: &str) -> Option<Tok> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let (radix, digits) = if bytes.len() > 1 && bytes[0] == b'0' {
        (8i64, &bytes[1..])
    } else {
        (10i64, bytes)
    };
    let limit = radix as u8;
    let mut value = 0i64;
    for &b in digits {
        let digit = HEX_VALUES[b as usize];
        if digit >= limit {
            return None;
        }
        value = value.checked_mul(radix)?.checked_add(i64::from(digit))?;
    }
    Some(Tok::Int(value))
}

/// A parser's read position in a token list.
pub struct Cursor {
    toks: Vec<Tok>,
    lines: Vec<u32>,
    pub pos: usize,
}

impl Cursor {
    pub fn new(tokens: Tokens) -> Self {
        Self {
            toks: tokens.toks,
            lines: tokens.lines,
            pos: 0,
        }
    }
    pub fn token_count(&self) -> usize {
        self.toks.len()
    }

    pub fn append(&mut self, tokens: Tokens) {
        self.toks.extend(tokens.toks);
        self.lines.extend(tokens.lines);
    }

    pub fn peek(&self) -> &Tok {
        self.peek_at(0)
    }

    pub fn peek_at(&self, ahead: usize) -> &Tok {
        self.toks.get(self.pos + ahead).unwrap_or(&Tok::Eof)
    }

    pub fn tok(&self, index: usize) -> &Tok {
        self.toks.get(index).unwrap_or(&Tok::Eof)
    }

    pub fn bump(&mut self) -> Tok {
        match self.toks.get(self.pos) {
            Some(t) => {
                let t = t.clone();
                self.pos += 1;
                t
            }
            None => Tok::Eof,
        }
    }

    #[inline]
    pub fn eat(&mut self, expected: &Tok) -> bool {
        let found = self.peek() == expected;
        if found {
            self.pos += 1;
        }
        found
    }

    pub fn expect(&mut self, expected: &Tok) -> Result<(), String> {
        if self.eat(expected) {
            Ok(())
        } else {
            Err(format!(
                "expected {}, found {}",
                describe(expected),
                describe(self.peek())
            ))
        }
    }

    pub fn expect_ident(&mut self) -> Result<String, String> {
        match self.toks.get(self.pos) {
            Some(Tok::Ident(s)) => {
                let name = s.as_str().to_string();
                self.pos += 1;
                Ok(name)
            }
            Some(other) => Err(format!("expected an identifier, found {}", describe(other))),
            None => Err(format!(
                "expected an identifier, found {}",
                describe(&Tok::Eof)
            )),
        }
    }

    pub fn is_ident(&self, keyword: &str) -> bool {
        matches!(self.peek(), Tok::Ident(s) if s.as_bytes() == keyword.as_bytes())
    }

    pub fn eat_ident(&mut self, keyword: &str) -> bool {
        let found = self.is_ident(keyword);
        if found {
            self.pos += 1;
        }
        found
    }

    pub fn at_end(&self) -> bool {
        *self.peek() == Tok::Eof
    }

    /// The source line of the current token.
    pub fn line(&self) -> u32 {
        self.line_at(self.pos)
    }

    /// Source line of the token at `index`.
    pub fn line_at(&self, index: usize) -> u32 {
        let i = index.min(self.lines.len().saturating_sub(1));
        self.lines.get(i).copied().unwrap_or(1)
    }

    /// From an opening `open` token, moves past its matching `close`; returns the index of `close`.
    pub fn skip_balanced(&mut self, open: &Tok, close: &Tok) -> Result<usize, String> {
        self.expect(open)?;
        let mut depth = 1;
        while !self.at_end() {
            let t = self.peek();
            if t == open {
                depth += 1;
            } else if t == close {
                depth -= 1;
                if depth == 0 {
                    let index = self.pos;
                    self.pos += 1;
                    return Ok(index);
                }
            }
            self.pos += 1;
        }
        Err(format!("unclosed {}", describe(open)))
    }
}

pub fn describe(tok: &Tok) -> String {
    match tok {
        Tok::Ident(s) => format!("'{s}'"),
        Tok::Int(v) => format!("'{v}'"),
        Tok::Float(v) => format!("'{v}'"),
        Tok::Eof => "end of source".into(),
        other => format!("'{}'", punctuation(other)),
    }
}

fn punctuation(tok: &Tok) -> &'static str {
    match tok {
        Tok::LParen => "(",
        Tok::RParen => ")",
        Tok::LBrace => "{",
        Tok::RBrace => "}",
        Tok::LBracket => "[",
        Tok::RBracket => "]",
        Tok::Comma => ",",
        Tok::Semi => ";",
        Tok::Colon => ":",
        Tok::Dot => ".",
        Tok::Question => "?",
        Tok::Plus => "+",
        Tok::Minus => "-",
        Tok::Star => "*",
        Tok::Slash => "/",
        Tok::Percent => "%",
        Tok::PlusEq => "+=",
        Tok::MinusEq => "-=",
        Tok::StarEq => "*=",
        Tok::SlashEq => "/=",
        Tok::PercentEq => "%=",
        Tok::PlusPlus => "++",
        Tok::MinusMinus => "--",
        Tok::Eq => "=",
        Tok::EqEq => "==",
        Tok::NotEq => "!=",
        Tok::Lt => "<",
        Tok::Le => "<=",
        Tok::Gt => ">",
        Tok::Ge => ">=",
        Tok::AndAnd => "&&",
        Tok::OrOr => "||",
        Tok::XorXor => "^^",
        Tok::Bang => "!",
        Tok::Amp => "&",
        Tok::Pipe => "|",
        Tok::Caret => "^",
        Tok::Tilde => "~",
        Tok::Shl => "<<",
        Tok::Shr => ">>",
        Tok::AmpEq => "&=",
        Tok::PipeEq => "|=",
        Tok::CaretEq => "^=",
        Tok::ShlEq => "<<=",
        Tok::ShrEq => ">>=",
        _ => "?",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ints(src: &str) -> Vec<i64> {
        lex(src)
            .expect("lex")
            .toks
            .into_iter()
            .filter_map(|t| match t {
                Tok::Int(v) => Some(v),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn integer_literal_bases() {
        assert_eq!(ints("077"), [63]);
        assert_eq!(ints("0"), [0]);
        assert_eq!(ints("00"), [0]);
        assert_eq!(ints("0x1f"), [31]);
        assert_eq!(ints("0X10"), [16]);
        assert_eq!(ints("077u"), [63]);
        assert_eq!(ints("123"), [123]);
        assert_eq!(ints("0x7fffffffffffffff"), [i64::MAX]);
        assert!(lex("08").is_err());
        assert!(lex("0x").is_err());
        assert!(lex("0xg").is_err());
        assert!(lex("0x8000000000000000").is_err());
        assert!(lex("9223372036854775808").is_err());
    }

    #[test]
    fn simple_float_matches_std_parse() {
        for text in [
            "0",
            "1",
            "123",
            "0.0",
            "1.0",
            "1.",
            ".0",
            "0001.000",
            "16777216.0",
        ] {
            let expected: f32 = text.parse().expect("std parse");
            assert_eq!(
                simple_float(text).map(f32::to_bits),
                Some(expected.to_bits()),
                "{text}"
            );
        }
        for text in [".5", "1.5", "16777217.0", "1.2.3", "", "."] {
            assert_eq!(simple_float(text), None, "{text}");
        }
        for src in [
            "0.0",
            "1.0",
            "1.5",
            ".5",
            "1e2",
            "1.0f",
            "1.5F",
            "1e2f",
            "16777216.0",
            "16777217.0",
        ] {
            let toks = lex(src).expect("lex");
            let expected: f32 = src
                .strip_suffix(['f', 'F'])
                .unwrap_or(src)
                .parse()
                .expect("parse");
            assert_eq!(toks.toks[0], Tok::Float(expected), "{src}");
        }
        for src in ["1f", "1F"] {
            assert!(lex(src).is_err(), "{src}");
        }
    }

    #[test]
    fn operators_comments_and_lines_match() {
        let src = "a <<= 1 >>= 2 <= 3 >= 4 == 5 != 6 && 7 || 8 ^^ 9 ++ -- += -= *= /= %= &= |= ^= << >> // tail\n/* x\ny */ b;";
        let toks = lex(src).expect("lex");
        let expected = [
            Tok::Ident("a".into()),
            Tok::ShlEq,
            Tok::Int(1),
            Tok::ShrEq,
            Tok::Int(2),
            Tok::Le,
            Tok::Int(3),
            Tok::Ge,
            Tok::Int(4),
            Tok::EqEq,
            Tok::Int(5),
            Tok::NotEq,
            Tok::Int(6),
            Tok::AndAnd,
            Tok::Int(7),
            Tok::OrOr,
            Tok::Int(8),
            Tok::XorXor,
            Tok::Int(9),
            Tok::PlusPlus,
            Tok::MinusMinus,
            Tok::PlusEq,
            Tok::MinusEq,
            Tok::StarEq,
            Tok::SlashEq,
            Tok::PercentEq,
            Tok::AmpEq,
            Tok::PipeEq,
            Tok::CaretEq,
            Tok::Shl,
            Tok::Shr,
            Tok::Ident("b".into()),
            Tok::Semi,
            Tok::Eof,
        ];
        assert_eq!(toks.toks, expected);
        assert_eq!(toks.lines.last().copied(), Some(3));
    }

    #[test]
    fn skip_balanced_returns_matching_index() {
        let mut c = Cursor::new(lex("(a(b)c)d").expect("lex"));
        assert_eq!(
            c.skip_balanced(&Tok::LParen, &Tok::RParen)
                .expect("balanced"),
            6
        );
        assert_eq!(*c.peek(), Tok::Ident("d".into()));
        let mut c = Cursor::new(lex("(a").expect("lex"));
        assert!(c.skip_balanced(&Tok::LParen, &Tok::RParen).is_err());
    }

    #[test]
    fn stripping_directives_keeps_tokens_and_lines() {
        let src =
            "#version 300 es\n  #extension GL_EXT_x : enable\nvoid main() {\n  float x = 1.0;\n}\n";
        let expected = lex("\n  \nvoid main() {\n  float x = 1.0;\n}\n").expect("lex");
        let mut out = Tokens::default();
        lex_into_stripping_directives(src, 1, &mut out).expect("lex");
        let line = out.lines.last().copied().unwrap_or(1);
        out.push(Tok::Eof, line);
        assert_eq!(out.toks, expected.toks);
        assert_eq!(out.lines, expected.lines);
    }

    #[test]
    fn short_and_long_identifiers_compare_equal() {
        let short = Ident::from("gl_Position");
        let long = Ident::from("gl_MaxCombinedTextureImageUnits");
        assert_eq!(short.as_str(), "gl_Position");
        assert_eq!(short.as_bytes(), b"gl_Position");
        assert_eq!(Tok::Ident(short.clone()), Tok::Ident("gl_Position".into()));
        assert_eq!(long.as_str(), "gl_MaxCombinedTextureImageUnits");
        assert_eq!(long.as_bytes(), b"gl_MaxCombinedTextureImageUnits");
        assert!(long == "gl_MaxCombinedTextureImageUnits");
        assert!(short != "gl_Positionx");
    }
}
