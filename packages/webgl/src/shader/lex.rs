// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shader lexer and token cursor.
//! Covers the GLSL ES 1.00 and 3.00 token sets, including hex integers, float exponents,
//! `u`/`f` suffixes, and the ES 3.00 bitwise and shift operators. Comments are skipped here
//! so the preprocessor can hand the lexer plain text.

/// One GLSL token.
#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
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
    let bytes = src.as_bytes();
    let mut line = first_line;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied().unwrap_or(0);
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && next == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && next == b'*' {
            i += 2;
            while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                line += u32::from(bytes[i] == b'\n');
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Ident(src[start..i].to_string()), line);
            continue;
        }
        if b.is_ascii_digit() || (b == b'.' && next.is_ascii_digit()) {
            let (tok, len) = lex_number(&src[i..]).map_err(|e| format!("line {line}: {e}"))?;
            out.push(tok, line);
            i += len;
            continue;
        }
        let (tok, len) = match (b, next, bytes.get(i + 2).copied().unwrap_or(0)) {
            (b'<', b'<', b'=') => (Tok::ShlEq, 3),
            (b'>', b'>', b'=') => (Tok::ShrEq, 3),
            (b'<', b'<', _) => (Tok::Shl, 2),
            (b'>', b'>', _) => (Tok::Shr, 2),
            (b'=', b'=', _) => (Tok::EqEq, 2),
            (b'!', b'=', _) => (Tok::NotEq, 2),
            (b'<', b'=', _) => (Tok::Le, 2),
            (b'>', b'=', _) => (Tok::Ge, 2),
            (b'&', b'&', _) => (Tok::AndAnd, 2),
            (b'|', b'|', _) => (Tok::OrOr, 2),
            (b'^', b'^', _) => (Tok::XorXor, 2),
            (b'+', b'=', _) => (Tok::PlusEq, 2),
            (b'-', b'=', _) => (Tok::MinusEq, 2),
            (b'*', b'=', _) => (Tok::StarEq, 2),
            (b'/', b'=', _) => (Tok::SlashEq, 2),
            (b'%', b'=', _) => (Tok::PercentEq, 2),
            (b'&', b'=', _) => (Tok::AmpEq, 2),
            (b'|', b'=', _) => (Tok::PipeEq, 2),
            (b'^', b'=', _) => (Tok::CaretEq, 2),
            (b'+', b'+', _) => (Tok::PlusPlus, 2),
            (b'-', b'-', _) => (Tok::MinusMinus, 2),
            (b'(', _, _) => (Tok::LParen, 1),
            (b')', _, _) => (Tok::RParen, 1),
            (b'{', _, _) => (Tok::LBrace, 1),
            (b'}', _, _) => (Tok::RBrace, 1),
            (b'[', _, _) => (Tok::LBracket, 1),
            (b']', _, _) => (Tok::RBracket, 1),
            (b',', _, _) => (Tok::Comma, 1),
            (b';', _, _) => (Tok::Semi, 1),
            (b':', _, _) => (Tok::Colon, 1),
            (b'.', _, _) => (Tok::Dot, 1),
            (b'?', _, _) => (Tok::Question, 1),
            (b'+', _, _) => (Tok::Plus, 1),
            (b'-', _, _) => (Tok::Minus, 1),
            (b'*', _, _) => (Tok::Star, 1),
            (b'/', _, _) => (Tok::Slash, 1),
            (b'%', _, _) => (Tok::Percent, 1),
            (b'=', _, _) => (Tok::Eq, 1),
            (b'<', _, _) => (Tok::Lt, 1),
            (b'>', _, _) => (Tok::Gt, 1),
            (b'!', _, _) => (Tok::Bang, 1),
            (b'&', _, _) => (Tok::Amp, 1),
            (b'|', _, _) => (Tok::Pipe, 1),
            (b'^', _, _) => (Tok::Caret, 1),
            (b'~', _, _) => (Tok::Tilde, 1),
            _ => return Err(format!("line {line}: unexpected character '{}'", b as char)),
        };
        out.push(tok, line);
        i += len;
    }
    Ok(())
}

/// Lexes the number at the start of `s`: decimal, `0x` hex or `0[0-7]+` octal integers, and
/// floats with an optional exponent. Strips the suffixes `f`/`F` and `u`/`U`.
fn lex_number(s: &str) -> Result<(Tok, usize), String> {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'0' && (bytes[1] | 0x20) == b'x' {
        let end = 2 + bytes[2..].iter().take_while(|b| b.is_ascii_hexdigit()).count();
        if end == 2 {
            return Err(format!("invalid number: {}", &s[..2]));
        }
        let v = i64::from_str_radix(&s[2..end], 16)
            .map_err(|_| format!("invalid number: {}", &s[..end]))?;
        let suffix = usize::from(matches!(bytes.get(end), Some(b'u' | b'U')));
        return Ok((Tok::Int(v), end + suffix));
    }
    let mut i = 0;
    let mut is_float = false;
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
        is_float |= bytes[i] == b'.';
        i += 1;
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        is_float = true;
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let digits = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == digits {
            return Err(format!("invalid number: {}", &s[..i]));
        }
    }
    let text = &s[..i];
    let invalid = || format!("invalid number: {text}");
    match bytes.get(i) {
        Some(b'f' | b'F') => Ok((Tok::Float(text.parse().map_err(|_| invalid())?), i + 1)),
        _ if is_float => Ok((Tok::Float(text.parse().map_err(|_| invalid())?), i)),
        Some(b'u' | b'U') => Ok((lex_int(text).ok_or_else(invalid)?, i + 1)),
        _ => Ok((lex_int(text).ok_or_else(invalid)?, i)),
    }
}

/// Parses an integer literal: a leading `0` with more digits means octal (`077` is `63`).
fn lex_int(text: &str) -> Option<Tok> {
    if text.len() > 1 && text.starts_with('0') {
        if text.bytes().any(|b| !(b'0'..=b'7').contains(&b)) {
            return None;
        }
        return i64::from_str_radix(&text[1..], 8).map(Tok::Int).ok();
    }
    text.parse().map(Tok::Int).ok()
}

/// A parser's read position in a token list.
pub struct Cursor {
    toks: Vec<Tok>,
    lines: Vec<u32>,
    pub pos: usize,
}

impl Cursor {
    pub fn new(tokens: Tokens) -> Self {
        Self { toks: tokens.toks, lines: tokens.lines, pos: 0 }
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
        let t = self.peek().clone();
        if self.pos < self.toks.len() {
            self.pos += 1;
        }
        t
    }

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
            Err(format!("expected {}, found {}", describe(expected), describe(self.peek())))
        }
    }

    pub fn expect_ident(&mut self) -> Result<String, String> {
        match self.bump() {
            Tok::Ident(s) => Ok(s),
            other => Err(format!("expected an identifier, found {}", describe(&other))),
        }
    }

    pub fn is_ident(&self, keyword: &str) -> bool {
        matches!(self.peek(), Tok::Ident(s) if s == keyword)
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
        let i = self.pos.min(self.lines.len().saturating_sub(1));
        self.lines.get(i).copied().unwrap_or(1)
    }

    /// From an opening `open` token, moves past its matching `close`; returns the index of `close`.
    pub fn skip_balanced(&mut self, open: &Tok, close: &Tok) -> Result<usize, String> {
        self.expect(open)?;
        let mut depth = 1;
        while !self.at_end() {
            let t = self.bump();
            if t == *open {
                depth += 1;
            } else if t == *close {
                depth -= 1;
                if depth == 0 {
                    return Ok(self.pos - 1);
                }
            }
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
        assert!(lex("08").is_err());
        assert!(lex("0x").is_err());
        assert!(lex("0xg").is_err());
    }
}
