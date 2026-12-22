// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact byte-level lexer and literal decoder for the single-pass compiler.

use smallvec::SmallVec;

use crate::atom::{Atom, AtomTable};
use crate::parser::ast::RegExpFlags;

use super::R;

/// Punctuator tokens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum P {
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Ellipsis,
    Semicolon,
    Comma,
    Colon,
    Question,
    QuestionQuestion,
    QuestionDot,
    Arrow,
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    PercentAssign,
    StarStarAssign,
    ShlAssign,
    ShrAssign,
    UshrAssign,
    BitAndAssign,
    BitOrAssign,
    BitXorAssign,
    AndAndAssign,
    OrOrAssign,
    NullishAssign,
    Lt,
    Gt,
    Le,
    Ge,
    EqEq,
    Neq,
    EqEqEq,
    NeqEq,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    StarStar,
    PlusPlus,
    MinusMinus,
    Shl,
    Shr,
    Ushr,
    BitAnd,
    BitOr,
    BitXor,
    Not,
    Tilde,
    AndAnd,
    OrOr,
}

/// Reserved keywords recognized by the lexer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kw {
    Break,
    Case,
    Catch,
    Class,
    Const,
    Continue,
    Debugger,
    Default,
    Delete,
    Do,
    Else,
    Enum,
    Export,
    Extends,
    False,
    Finally,
    For,
    Function,
    If,
    Import,
    In,
    Instanceof,
    Let,
    New,
    Null,
    Return,
    Super,
    Switch,
    This,
    Throw,
    True,
    Try,
    Typeof,
    Var,
    Void,
    While,
    With,
    Await,
    Yield,
}

/// Token kind with interned identifiers and decoded numbers.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Tk {
    Eof,
    Ident(Atom),
    Keyword(Kw),
    Number(f64),
    Str,
    Regex { flags: u16, pattern_end: u32 },
    Punct(P),
}

/// One token with byte span and preceding line-break flag.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Token {
    pub kind: Tk,
    pub start: u32,
    pub end: u32,
    pub line_before: bool,
}

/// Compact stateful lexer for the fast-path ECMAScript subset.
#[derive(Clone)]
pub(crate) struct Lexer<'s> {
    pub src: &'s str,
    pub bytes: &'s [u8],
    pub pos: usize,
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_part(b: u8) -> bool {
    is_ident_start(b) || b.is_ascii_digit()
}

const fn ident_lut() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            table[i] = 3;
        } else if b.is_ascii_digit() {
            table[i] = 2;
        }
        i += 1;
    }
    table
}

static IDENT: [u8; 256] = ident_lut();

const fn trivia_lut() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        table[i] = match b {
            b' ' | b'\t' | 0x0B | 0x0C => 1,
            b'\n' | b'\r' => 2,
            b'/' => 3,
            _ if b >= 0x80 => 4,
            _ => 0,
        };
        i += 1;
    }
    table
}

static TRIVIA: [u8; 256] = trivia_lut();

#[inline]
fn is_ls_ps_at(bytes: &[u8], pos: usize) -> bool {
    bytes.get(pos) == Some(&0xE2)
        && bytes.get(pos + 1) == Some(&0x80)
        && matches!(bytes.get(pos + 2), Some(0xA8 | 0xA9))
}

fn ident_words(bytes: &[u8], start: usize, end: usize) -> (u64, u64) {
    let len = end - start;
    let mut w0 = 0u64;
    if start + 8 <= bytes.len() {
        if let Ok(chunk) = <[u8; 8]>::try_from(&bytes[start..start + 8]) {
            w0 = u64::from_le_bytes(chunk);
        }
    } else {
        for k in 0..len.min(8) {
            w0 |= u64::from(bytes[start + k]) << (k * 8);
        }
    }
    if len < 8 {
        w0 &= (1u64 << (len * 8)) - 1;
    }
    let mut w1 = 0u64;
    if len > 8 {
        if start + 16 <= bytes.len() {
            if let Ok(chunk) = <[u8; 8]>::try_from(&bytes[start + 8..start + 16]) {
                w1 = u64::from_le_bytes(chunk);
            }
        } else {
            for k in 0..(len - 8).min(8) {
                w1 |= u64::from(bytes[start + 8 + k]) << (k * 8);
            }
        }
        let n = len - 8;
        if n < 8 {
            w1 &= (1u64 << (n * 8)) - 1;
        }
    }
    (w0, w1)
}

fn keyword(b: &[u8]) -> Option<Kw> {
    Some(match b.len() {
        2 => match b {
            [b'd', b'o'] => Kw::Do,
            [b'i', b'f'] => Kw::If,
            [b'i', b'n'] => Kw::In,
            _ => return None,
        },
        3 => match b {
            [b'f', b'o', b'r'] => Kw::For,
            [b'l', b'e', b't'] => Kw::Let,
            [b'n', b'e', b'w'] => Kw::New,
            [b't', b'r', b'y'] => Kw::Try,
            [b'v', b'a', b'r'] => Kw::Var,
            _ => return None,
        },
        4 => match b {
            [b'c', b'a', b's', b'e'] => Kw::Case,
            [b'e', b'l', b's', b'e'] => Kw::Else,
            [b'e', b'n', b'u', b'm'] => Kw::Enum,
            [b'n', b'u', b'l', b'l'] => Kw::Null,
            [b't', b'h', b'i', b's'] => Kw::This,
            [b't', b'r', b'u', b'e'] => Kw::True,
            [b'v', b'o', b'i', b'd'] => Kw::Void,
            [b'w', b'i', b't', b'h'] => Kw::With,
            _ => return None,
        },
        5 => match b {
            [b'a', b'w', b'a', b'i', b't'] => Kw::Await,
            [b'b', b'r', b'e', b'a', b'k'] => Kw::Break,
            [b'c', b'a', b't', b'c', b'h'] => Kw::Catch,
            [b'c', b'l', b'a', b's', b's'] => Kw::Class,
            [b'c', b'o', b'n', b's', b't'] => Kw::Const,
            [b'f', b'a', b'l', b's', b'e'] => Kw::False,
            [b's', b'u', b'p', b'e', b'r'] => Kw::Super,
            [b't', b'h', b'r', b'o', b'w'] => Kw::Throw,
            [b'w', b'h', b'i', b'l', b'e'] => Kw::While,
            [b'y', b'i', b'e', b'l', b'd'] => Kw::Yield,
            _ => return None,
        },
        6 => match b {
            [b'd', b'e', b'l', b'e', b't', b'e'] => Kw::Delete,
            [b'e', b'x', b'p', b'o', b'r', b't'] => Kw::Export,
            [b'i', b'm', b'p', b'o', b'r', b't'] => Kw::Import,
            [b'r', b'e', b't', b'u', b'r', b'n'] => Kw::Return,
            [b's', b'w', b'i', b't', b'c', b'h'] => Kw::Switch,
            [b't', b'y', b'p', b'e', b'o', b'f'] => Kw::Typeof,
            _ => return None,
        },
        7 => match b {
            [b'd', b'e', b'f', b'a', b'u', b'l', b't'] => Kw::Default,
            [b'e', b'x', b't', b'e', b'n', b'd', b's'] => Kw::Extends,
            [b'f', b'i', b'n', b'a', b'l', b'l', b'y'] => Kw::Finally,
            _ => return None,
        },
        8 => match b {
            [b'c', b'o', b'n', b't', b'i', b'n', b'u', b'e'] => Kw::Continue,
            [b'd', b'e', b'b', b'u', b'g', b'g', b'e', b'r'] => Kw::Debugger,
            [b'f', b'u', b'n', b'c', b't', b'i', b'o', b'n'] => Kw::Function,
            _ => return None,
        },
        10 => match b {
            [b'i', b'n', b's', b't', b'a', b'n', b'c', b'e', b'o', b'f'] => Kw::Instanceof,
            _ => return None,
        },
        _ => return None,
    })
}

/// Direct-mapped cache from packed identifier bytes to interned atoms.
pub(crate) struct IdentCache {
    entries: [(u64, u64, u8, Atom); 128],
}

impl IdentCache {
    pub(super) fn new() -> Self {
        Self {
            entries: [(0, 0, 0, Atom::INVALID); 128],
        }
    }
}

fn punct(bytes: &[u8], s: usize) -> Option<(usize, P)> {
    let b = *bytes.get(s)?;
    match b {
        b'{' => return Some((1, P::LBrace)),
        b'}' => return Some((1, P::RBrace)),
        b'(' => return Some((1, P::LParen)),
        b')' => return Some((1, P::RParen)),
        b'[' => return Some((1, P::LBracket)),
        b']' => return Some((1, P::RBracket)),
        b';' => return Some((1, P::Semicolon)),
        b',' => return Some((1, P::Comma)),
        b':' => return Some((1, P::Colon)),
        b'~' => return Some((1, P::Tilde)),
        _ => {}
    }
    let b1 = bytes.get(s + 1).copied();
    let found = match b {
        b'.' => {
            if b1 == Some(b'.') && bytes.get(s + 2) == Some(&b'.') {
                (3, P::Ellipsis)
            } else {
                (1, P::Dot)
            }
        }
        b'?' => match b1 {
            Some(b'?') => {
                if bytes.get(s + 2) == Some(&b'=') {
                    (3, P::NullishAssign)
                } else {
                    (2, P::QuestionQuestion)
                }
            }
            Some(b'.') => (2, P::QuestionDot),
            _ => (1, P::Question),
        },
        b'=' => match b1 {
            Some(b'=') => {
                if bytes.get(s + 2) == Some(&b'=') {
                    (3, P::EqEqEq)
                } else {
                    (2, P::EqEq)
                }
            }
            Some(b'>') => (2, P::Arrow),
            _ => (1, P::Assign),
        },
        b'!' => match b1 {
            Some(b'=') => {
                if bytes.get(s + 2) == Some(&b'=') {
                    (3, P::NeqEq)
                } else {
                    (2, P::Neq)
                }
            }
            _ => (1, P::Not),
        },
        b'<' => match b1 {
            Some(b'<') => {
                if bytes.get(s + 2) == Some(&b'=') {
                    (3, P::ShlAssign)
                } else {
                    (2, P::Shl)
                }
            }
            Some(b'=') => (2, P::Le),
            // This starts a comment in a script, which only the AST compiler knows how to skip.
            // Read as operators, `a <!--b` would compare `a` with the negation of `--b`.
            Some(b'!') if bytes[s..].starts_with(b"<!--") => return None,
            _ => (1, P::Lt),
        },
        b'>' => match b1 {
            Some(b'>') => match bytes.get(s + 2) {
                Some(b'>') => {
                    if bytes.get(s + 3) == Some(&b'=') {
                        (4, P::UshrAssign)
                    } else {
                        (3, P::Ushr)
                    }
                }
                Some(b'=') => (3, P::ShrAssign),
                _ => (2, P::Shr),
            },
            Some(b'=') => (2, P::Ge),
            _ => (1, P::Gt),
        },
        b'+' => match b1 {
            Some(b'+') => (2, P::PlusPlus),
            Some(b'=') => (2, P::PlusAssign),
            _ => (1, P::Plus),
        },
        b'-' => match b1 {
            Some(b'-') => (2, P::MinusMinus),
            Some(b'=') => (2, P::MinusAssign),
            _ => (1, P::Minus),
        },
        b'*' => match b1 {
            Some(b'*') => {
                if bytes.get(s + 2) == Some(&b'=') {
                    (3, P::StarStarAssign)
                } else {
                    (2, P::StarStar)
                }
            }
            Some(b'=') => (2, P::StarAssign),
            _ => (1, P::Star),
        },
        b'/' => {
            if b1 == Some(b'=') {
                (2, P::SlashAssign)
            } else {
                (1, P::Slash)
            }
        }
        b'%' => {
            if b1 == Some(b'=') {
                (2, P::PercentAssign)
            } else {
                (1, P::Percent)
            }
        }
        b'&' => match b1 {
            Some(b'&') => {
                if bytes.get(s + 2) == Some(&b'=') {
                    (3, P::AndAndAssign)
                } else {
                    (2, P::AndAnd)
                }
            }
            Some(b'=') => (2, P::BitAndAssign),
            _ => (1, P::BitAnd),
        },
        b'|' => match b1 {
            Some(b'|') => {
                if bytes.get(s + 2) == Some(&b'=') {
                    (3, P::OrOrAssign)
                } else {
                    (2, P::OrOr)
                }
            }
            Some(b'=') => (2, P::BitOrAssign),
            _ => (1, P::BitOr),
        },
        b'^' => {
            if b1 == Some(b'=') {
                (2, P::BitXorAssign)
            } else {
                (1, P::BitXor)
            }
        }
        _ => return None,
    };
    Some(found)
}

impl<'s> Lexer<'s> {
    pub(super) fn new(src: &'s str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_comment(&mut self, line_before: &mut bool) -> R<bool> {
        let bytes = self.bytes;
        match bytes.get(self.pos + 1) {
            Some(b'/') => {
                self.pos += 2;
                while let Some(&c) = bytes.get(self.pos) {
                    if c == b'\n' || c == b'\r' || (c == 0xE2 && is_ls_ps_at(bytes, self.pos)) {
                        break;
                    }
                    self.pos += 1;
                }
                Ok(true)
            }
            Some(b'*') => {
                self.pos += 2;
                loop {
                    let Some(&c) = bytes.get(self.pos) else {
                        return Err(());
                    };
                    if c == b'*' && bytes.get(self.pos + 1) == Some(&b'/') {
                        self.pos += 2;
                        return Ok(true);
                    }
                    if c == b'\n' || c == b'\r' || (c == 0xE2 && is_ls_ps_at(bytes, self.pos)) {
                        *line_before = true;
                    }
                    self.pos += 1;
                }
            }
            _ => Ok(false),
        }
    }

    pub(super) fn lex(&mut self, atoms: &mut AtomTable, cache: &mut IdentCache) -> R<Token> {
        let bytes = self.bytes;
        let mut line_before = false;
        loop {
            let Some(&b) = bytes.get(self.pos) else {
                return Ok(Token {
                    kind: Tk::Eof,
                    start: self.pos as u32,
                    end: self.pos as u32,
                    line_before,
                });
            };
            match TRIVIA[b as usize] {
                0 => break,
                1 => self.pos += 1,
                2 => {
                    line_before = true;
                    self.pos += 1;
                }
                3 => {
                    if !self.skip_comment(&mut line_before)? {
                        break;
                    }
                }
                _ => {
                    if !is_ls_ps_at(bytes, self.pos) {
                        return Err(());
                    }
                    line_before = true;
                    self.pos += 3;
                }
            }
        }
        let start = self.pos;
        let b = bytes[start];
        let flag = IDENT[b as usize];
        let kind = if flag & 1 != 0 {
            let mut end = start + 1;
            while end < bytes.len() && IDENT[bytes[end] as usize] & 2 != 0 {
                end += 1;
            }
            self.pos = end;
            let text = &bytes[start..end];
            if let Some(kw) = keyword(text) {
                Tk::Keyword(kw)
            } else {
                let len = end - start;
                if len <= 16 {
                    let (w0, w1) = ident_words(bytes, start, end);
                    let hash = w0
                        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                        .wrapping_add(w1.rotate_left(23))
                        .wrapping_add(len as u64);
                    let slot = ((hash >> 56) as usize) & 127;
                    let entry = cache.entries[slot];
                    if entry.2 as usize == len && entry.0 == w0 && entry.1 == w1 {
                        Tk::Ident(entry.3)
                    } else {
                        let atom = atoms.intern(&self.src[start..end]);
                        cache.entries[slot] = (w0, w1, len as u8, atom);
                        Tk::Ident(atom)
                    }
                } else {
                    Tk::Ident(atoms.intern(&self.src[start..end]))
                }
            }
        } else if flag & 2 != 0
            || (b == b'.' && bytes.get(start + 1).is_some_and(u8::is_ascii_digit))
        {
            self.lex_number(start)?
        } else if b == b'"' || b == b'\'' {
            self.lex_string(start)?
        } else {
            let (n, p) = punct(bytes, start).ok_or(())?;
            self.pos = start + n;
            Tk::Punct(p)
        };
        Ok(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line_before,
        })
    }

    fn lex_number(&mut self, start: usize) -> R<Tk> {
        let bytes = self.bytes;
        let mut i = start;
        if bytes[i] == b'0'
            && matches!(
                bytes.get(i + 1),
                Some(b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
            )
        {
            let radix = match bytes[i + 1] {
                b'x' | b'X' => 16,
                b'b' | b'B' => 2,
                _ => 8,
            };
            i += 2;
            let digits_start = i;
            let mut value = 0u64;
            let mut count = 0usize;
            while let Some(&c) = bytes.get(i) {
                let d = match c {
                    b'0'..=b'9' => u32::from(c - b'0'),
                    b'a'..=b'f' => u32::from(c - b'a' + 10),
                    b'A'..=b'F' => u32::from(c - b'A' + 10),
                    _ => break,
                };
                if d >= radix || count >= 16 {
                    return Err(());
                }
                value = value * u64::from(radix) + u64::from(d);
                count += 1;
                i += 1;
            }
            if i == digits_start || bytes.get(i).is_some_and(|&c| is_ident_part(c) || c == b'_') {
                return Err(());
            }
            self.pos = i;
            return Ok(Tk::Number(value as f64));
        }
        if bytes[i] == b'0' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            return Err(());
        }
        let mut saw_digit = bytes[i].is_ascii_digit();
        let mut int_val = 0u64;
        let mut int_ok = true;
        let mut digits = 0usize;
        while let Some(&c) = bytes.get(i)
            && c.is_ascii_digit()
        {
            if digits < 15 {
                int_val = int_val * 10 + u64::from(c - b'0');
            } else {
                int_ok = false;
            }
            digits += 1;
            i += 1;
        }
        let mut is_int = true;
        if bytes.get(i) == Some(&b'.') {
            is_int = false;
            i += 1;
            while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
                saw_digit = true;
            }
        }
        if !saw_digit {
            return Err(());
        }
        if matches!(bytes.get(i), Some(b'e' | b'E')) {
            is_int = false;
            i += 1;
            if matches!(bytes.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
                return Err(());
            }
            while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        if bytes.get(i).is_some_and(|&c| is_ident_part(c) || c == b'_') {
            return Err(());
        }
        if is_int && int_ok {
            self.pos = i;
            return Ok(Tk::Number(int_val as f64));
        }
        let text = &self.src[start..i];
        let fixed;
        let slice = if text.starts_with('.') {
            fixed = format!("0{text}");
            fixed.as_str()
        } else if text.ends_with('.') {
            fixed = format!("{text}0");
            fixed.as_str()
        } else {
            text
        };
        let value: f64 = slice.parse().map_err(|_| ())?;
        self.pos = i;
        Ok(Tk::Number(value))
    }

    fn lex_string(&mut self, start: usize) -> R<Tk> {
        let bytes = self.bytes;
        let quote = bytes[start];
        let mut i = start + 1;
        loop {
            let Some(&b) = bytes.get(i) else {
                return Err(());
            };
            if b == quote {
                self.pos = i + 1;
                return Ok(Tk::Str);
            }
            if b == b'\\' {
                i += 1;
                match bytes.get(i) {
                    Some(b'\r') => {
                        i += 1;
                        if bytes.get(i) == Some(&b'\n') {
                            i += 1;
                        }
                    }
                    Some(_) => i += 1,
                    None => return Err(()),
                }
                continue;
            }
            if b == b'\n' || b == b'\r' {
                return Err(());
            }
            i += 1;
        }
    }

    pub(super) fn relex_regex(&mut self, start: usize) -> R<Token> {
        let bytes = self.bytes;
        let src = self.src;
        let mut i = start + 1;
        let mut in_class = false;
        let pattern_end;
        loop {
            let Some(&b) = bytes.get(i) else {
                return Err(());
            };
            match b {
                b'\\' => {
                    let Some(&esc) = bytes.get(i + 1) else {
                        return Err(());
                    };
                    if esc == b'\n' || esc == b'\r' {
                        return Err(());
                    }
                    if esc >= 0x80 {
                        let ch = src[i + 1..].chars().next().ok_or(())?;
                        if matches!(ch, '\u{2028}' | '\u{2029}') {
                            return Err(());
                        }
                        i += 1 + ch.len_utf8();
                    } else {
                        i += 2;
                    }
                }
                b'\n' | b'\r' => return Err(()),
                b if b >= 0x80 => {
                    let ch = src[i..].chars().next().ok_or(())?;
                    if matches!(ch, '\u{2028}' | '\u{2029}') {
                        return Err(());
                    }
                    i += ch.len_utf8();
                }
                b'[' => {
                    in_class = true;
                    i += 1;
                }
                b']' => {
                    in_class = false;
                    i += 1;
                }
                b'/' if !in_class => {
                    pattern_end = i;
                    i += 1;
                    break;
                }
                _ => i += 1,
            }
        }
        let mut bits = 0u16;
        while let Some(&c) = bytes.get(i) {
            if !c.is_ascii_alphabetic() {
                break;
            }
            let bit = match c {
                b'd' => RegExpFlags::HAS_INDICES,
                b'g' => RegExpFlags::GLOBAL,
                b'i' => RegExpFlags::IGNORE_CASE,
                b'm' => RegExpFlags::MULTILINE,
                b's' => RegExpFlags::DOT_ALL,
                b'u' => RegExpFlags::UNICODE,
                b'v' => RegExpFlags::UNICODE_SETS,
                b'y' => RegExpFlags::STICKY,
                _ => return Err(()),
            };
            if bits & bit != 0 {
                return Err(());
            }
            bits |= bit;
            i += 1;
        }
        if bits & RegExpFlags::UNICODE != 0 && bits & RegExpFlags::UNICODE_SETS != 0 {
            return Err(());
        }
        if bytes.get(i).is_some_and(|&c| is_ident_part(c) || c == b'_') {
            return Err(());
        }
        self.pos = i;
        Ok(Token {
            kind: Tk::Regex {
                flags: bits,
                pattern_end: pattern_end as u32,
            },
            start: start as u32,
            end: i as u32,
            line_before: false,
        })
    }
}

fn hex_val(byte: u8) -> Option<u32> {
    Some(match byte {
        b'0'..=b'9' => u32::from(byte - b'0'),
        b'a'..=b'f' => u32::from(byte - b'a' + 10),
        b'A'..=b'F' => u32::from(byte - b'A' + 10),
        _ => return None,
    })
}

fn decode_unicode_escape(bytes: &[u8], i: &mut usize) -> R<SmallVec<[u16; 2]>> {
    let mut out = SmallVec::new();
    if bytes.get(*i + 1) == Some(&b'{') {
        *i += 2;
        let mut cp = 0u32;
        let mut digits = 0usize;
        while let Some(&h) = bytes.get(*i) {
            if h == b'}' {
                break;
            }
            cp = cp * 16 + hex_val(h).ok_or(())?;
            digits += 1;
            if digits > 6 {
                return Err(());
            }
            *i += 1;
        }
        if digits == 0 || bytes.get(*i) != Some(&b'}') || cp > 0x10FFFF {
            return Err(());
        }
        *i += 1;
        if cp <= 0xFFFF {
            out.push(cp as u16);
        } else {
            let scaled = cp - 0x10000;
            out.push(0xD800 + (scaled >> 10) as u16);
            out.push(0xDC00 + (scaled & 0x3FF) as u16);
        }
    } else {
        let mut cp = 0u32;
        for k in 1..=4 {
            cp = cp * 16 + hex_val(*bytes.get(*i + k).ok_or(())?).ok_or(())?;
        }
        out.push(cp as u16);
        *i += 5;
    }
    Ok(out)
}

/// Decodes a quoted string token span into UTF-16 code units.
pub(crate) fn decode_string_units(
    src: &str,
    start: u32,
    end: u32,
    decode_surrogates: bool,
) -> R<SmallVec<[u16; 32]>> {
    let bytes = src.as_bytes();
    let (start, end) = (start as usize, end as usize);
    if end < start + 2 || bytes[start] != bytes[end - 1] {
        return Err(());
    }
    let body_end = end - 1;
    let mut i = start + 1;
    let mut out = SmallVec::new();
    while i < body_end {
        let b = bytes[i];
        if b < 0x80 && b != b'\\' {
            out.push(u16::from(b));
            i += 1;
            continue;
        }
        if b >= 0x80 {
            let ch = src[i..].chars().next().ok_or(())?;
            if decode_surrogates && let Some(unit) = crate::parser::surrogate_placeholder_unit(ch) {
                out.push(unit);
            } else {
                let mut buf = [0u16; 2];
                out.extend_from_slice(ch.encode_utf16(&mut buf));
            }
            i += ch.len_utf8();
            continue;
        }
        i += 1;
        let Some(&e) = bytes.get(i) else {
            return Err(());
        };
        if i >= body_end {
            return Err(());
        }
        match e {
            b'n' => {
                out.push(10);
                i += 1;
            }
            b'r' => {
                out.push(13);
                i += 1;
            }
            b't' => {
                out.push(9);
                i += 1;
            }
            b'b' => {
                out.push(8);
                i += 1;
            }
            b'f' => {
                out.push(12);
                i += 1;
            }
            b'v' => {
                out.push(11);
                i += 1;
            }
            b'0' if !bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                out.push(0);
                i += 1;
            }
            b'0'..=b'9' => return Err(()),
            b'x' => {
                let hi = hex_val(*bytes.get(i + 1).ok_or(())?).ok_or(())?;
                let lo = hex_val(*bytes.get(i + 2).ok_or(())?).ok_or(())?;
                out.push((hi * 16 + lo) as u16);
                i += 3;
            }
            b'u' => {
                out.extend_from_slice(&decode_unicode_escape(bytes, &mut i)?);
            }
            b'\r' => {
                i += 1;
                if bytes.get(i) == Some(&b'\n') {
                    i += 1;
                }
            }
            b'\n' => i += 1,
            e if e >= 0x80 => {
                let ch = src[i..].chars().next().ok_or(())?;
                if decode_surrogates
                    && let Some(unit) = crate::parser::surrogate_placeholder_unit(ch)
                {
                    out.push(unit);
                } else if !matches!(ch, '\u{2028}' | '\u{2029}') {
                    let mut buf = [0u16; 2];
                    out.extend_from_slice(ch.encode_utf16(&mut buf));
                }
                i += ch.len_utf8();
            }
            other => {
                out.push(u16::from(other));
                i += 1;
            }
        }
    }
    Ok(out)
}

/// Returns the canonical flag string units for a RegExpFlags bitmask.
pub(crate) fn regexp_flag_units(flags: u16) -> SmallVec<[u16; 8]> {
    let mut out = SmallVec::new();
    for (bit, ch) in [
        (RegExpFlags::HAS_INDICES, b'd'),
        (RegExpFlags::GLOBAL, b'g'),
        (RegExpFlags::IGNORE_CASE, b'i'),
        (RegExpFlags::MULTILINE, b'm'),
        (RegExpFlags::DOT_ALL, b's'),
        (RegExpFlags::UNICODE, b'u'),
        (RegExpFlags::UNICODE_SETS, b'v'),
        (RegExpFlags::STICKY, b'y'),
    ] {
        if flags & bit != 0 {
            out.push(u16::from(ch));
        }
    }
    out
}
