// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Byte/UTF-8 ES2025 lexer with SWAR ASCII fast paths and context re-lexing.

mod ident;
mod literals;
mod strings;
mod swar;

use memchr::{memchr2, memmem};
use crate::error::{JsError, Span};
use crate::parser::ast::RegExpFlags;

pub(crate) use ident::decode_identifier;
pub(crate) use strings::{decode_string, decode_template_quasi};

/// Hard reserved keywords.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kw {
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
}

/// Punctuation and operator tokens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Punct {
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
    Question,
    QuestionQuestion,
    QuestionDot,
    Colon,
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
}

/// Token kinds produced by the lexer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TokenKind {
    Eof,
    Ident {
        has_escape: bool,
    },
    PrivateIdent {
        has_escape: bool,
    },
    Keyword(Kw),
    Number {
        value: f64,
        legacy_octal: bool,
    },
    BigInt,
    String,
    TemplateNoSub,
    TemplateHead,
    TemplateMiddle,
    TemplateTail,
    RegExp {
        flags: RegExpFlags,
        pattern_end: u32,
    },
    Punct(Punct),
}

/// Token with source span and automatic-semicolon-insertion flag.
#[derive(Clone, Debug)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    pub line_terminator_before: bool,
}

/// Saved lexer position for parser checkpointing and lookahead.
#[derive(Clone, Copy, Debug)]
pub struct LexerState {
    pub(crate) pos: u32,
}

/// Zero-copy byte lexer over a UTF-8 source buffer.
pub struct Lexer<'a> {
    pub(crate) source: &'a str,
    pub(crate) bytes: &'a [u8],
    pub(crate) pos: u32,
}

impl<'a> Lexer<'a> {
    /// Creates a lexer positioned at the start of `source`.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
        }
    }

    /// Captures the current position.
    #[inline]
    pub fn state(&self) -> LexerState {
        LexerState { pos: self.pos }
    }

    /// Restores a previously captured position.
    #[inline]
    pub fn restore(&mut self, state: LexerState) {
        self.pos = state.pos;
    }

    /// Lexes the next token, skipping whitespace and comments first.
    pub fn next_token(&mut self) -> Result<Token, JsError> {
        let line_terminator_before = self.skip_trivia()?;
        let start = self.pos as usize;
        if start >= self.bytes.len() {
            return Ok(Token {
                kind: TokenKind::Eof,
                span: Span::new(self.pos, self.pos),
                line_terminator_before,
            });
        }
        let kind = self.lex_token(start)?;
        let end = self.pos;
        let span = match kind {
            TokenKind::TemplateNoSub => Span::new(start as u32 + 1, end.saturating_sub(1)),
            TokenKind::TemplateHead => Span::new(start as u32 + 1, end.saturating_sub(2)),
            _ => Span::new(start as u32, end),
        };
        Ok(Token {
            kind,
            span,
            line_terminator_before,
        })
    }

    fn skip_trivia(&mut self) -> Result<bool, JsError> {
        let mut had_line_term = false;
        while let Some(&b) = self.bytes.get(self.pos as usize) {
            match b {
                b' ' | b'\t' | 0x0B | 0x0C => self.pos += 1,
                b'\n' => {
                    had_line_term = true;
                    self.pos += 1;
                }
                b'\r' => {
                    had_line_term = true;
                    self.pos += 1;
                    if self.bytes.get(self.pos as usize) == Some(&b'\n') {
                        self.pos += 1;
                    }
                }
                b'/' if self.bytes.get(self.pos as usize + 1) == Some(&b'/') => {
                    let p = self.pos as usize + 2;
                    self.pos = scan_line_comment(self.bytes, p) as u32;
                }
                b'/' if self.bytes.get(self.pos as usize + 1) == Some(&b'*') => {
                    self.skip_block_comment(&mut had_line_term)?;
                }
                b'<' if cfg!(feature = "annex-b") && self.at_html_open() => {
                    self.pos += 4;
                    self.pos = scan_line_comment(self.bytes, self.pos as usize) as u32;
                }
                b'-' if cfg!(feature = "annex-b")
                    && (had_line_term || self.pos == 0)
                    && self.at_html_close() =>
                {
                    self.pos += 3;
                    self.pos = scan_line_comment(self.bytes, self.pos as usize) as u32;
                }
                b'#' if self.at_hashbang_start()
                    && self.bytes.get(self.pos as usize + 1) == Some(&b'!') =>
                {
                    self.pos += 2;
                    self.pos = scan_line_comment(self.bytes, self.pos as usize) as u32;
                    had_line_term = false;
                }
                _ if b >= 0x80 => {
                    if !self.consume_unicode_space(&mut had_line_term)? {
                        break;
                    }
                }
                _ => break,
            }
        }
        Ok(had_line_term)
    }

    fn at_html_open(&self) -> bool {
        self.bytes.get(self.pos as usize..self.pos as usize + 4) == Some(b"<!--")
    }

    fn at_html_close(&self) -> bool {
        self.bytes.get(self.pos as usize..self.pos as usize + 3) == Some(b"-->")
    }

    fn at_hashbang_start(&self) -> bool {
        let pos = self.pos as usize;
        pos == 0 || (pos == 3 && self.bytes.starts_with(&[0xEF, 0xBB, 0xBF]))
    }

    fn skip_block_comment(&mut self, had_line_term: &mut bool) -> Result<(), JsError> {
        let start = self.pos as usize;
        let body = &self.bytes[start + 2..];
        let Some(rel) = memmem::find(body, b"*/") else {
            return Err(JsError::syntax(
                "Unterminated comment",
                Span::new(start as u32, self.bytes.len() as u32),
            ));
        };
        if swar::has_line_terminator(&body[..rel]) {
            *had_line_term = true;
        }
        self.pos = (start + 2 + rel + 2) as u32;
        Ok(())
    }

    fn consume_unicode_space(&mut self, had_line_term: &mut bool) -> Result<bool, JsError> {
        let Some(ch) = self.source[self.pos as usize..].chars().next() else {
            return Ok(false);
        };
        if is_line_terminator_char(ch) {
            *had_line_term = true;
        } else if !is_whitespace_char(ch) {
            return Ok(false);
        }
        self.pos += ch.len_utf8() as u32;
        Ok(true)
    }

    fn lex_token(&mut self, start: usize) -> Result<TokenKind, JsError> {
        let b = self.bytes[start];
        match b {
            b'"' | b'\'' => strings::lex_string(self, start),
            b'`' => strings::lex_template_start(self, start),
            b'0'..=b'9' => literals::lex_number(self, start),
            b'.' if self.bytes.get(start + 1).is_some_and(u8::is_ascii_digit) => {
                literals::lex_number(self, start)
            }
            b'#' => {
                let (end, kind) = ident::lex_ident(start, self.source, self.bytes, true)?;
                self.pos = end as u32;
                Ok(kind)
            }
            b'\\' => {
                let (end, kind) = ident::lex_ident(start, self.source, self.bytes, false)?;
                self.pos = end as u32;
                Ok(kind)
            }
            b if ident::is_ascii_ident_start(b) => {
                let (end, kind) = ident::lex_ident(start, self.source, self.bytes, false)?;
                self.pos = end as u32;
                Ok(kind)
            }
            b if b >= 0x80 => {
                let ch = self.source[start..].chars().next().unwrap_or('\0');
                if ident::is_ident_start_char(ch) {
                    let (end, kind) = ident::lex_ident(start, self.source, self.bytes, false)?;
                    self.pos = end as u32;
                    Ok(kind)
                } else {
                    self.pos += ch.len_utf8() as u32;
                    Err(JsError::syntax(
                        "Invalid or unexpected token",
                        Span::new(start as u32, self.pos),
                    ))
                }
            }
            _ => {
                let (kind, consumed) = lex_punct(self.bytes, start)?;
                self.pos = (start + consumed) as u32;
                Ok(TokenKind::Punct(kind))
            }
        }
    }

    /// Re-lexes a RegExp literal starting at the current position (a `/`).
    pub fn lex_regexp(&mut self) -> Result<Token, JsError> {
        literals::lex_regexp(self)
    }

    /// Scans a template continuation after a `}` at `after_brace`.
    pub fn lex_template_continuation(&mut self, after_brace: usize) -> Result<Token, JsError> {
        self.pos = after_brace as u32;
        strings::lex_template_continue(self, after_brace)
    }
}

fn lex_punct(bytes: &[u8], start: usize) -> Result<(Punct, usize), JsError> {
    let b = bytes[start];
    let next = bytes.get(start + 1).copied();
    let second = bytes.get(start + 2).copied();
    let third = bytes.get(start + 3).copied();
    let single = match b {
        b'{' => Punct::LBrace,
        b'}' => Punct::RBrace,
        b'(' => Punct::LParen,
        b')' => Punct::RParen,
        b'[' => Punct::LBracket,
        b']' => Punct::RBracket,
        b';' => Punct::Semicolon,
        b',' => Punct::Comma,
        b':' => Punct::Colon,
        b'~' => Punct::Tilde,
        b'@' => {
            return Err(JsError::syntax(
                "Invalid or unexpected token",
                Span::new(start as u32, start as u32 + 1),
            ));
        }
        _ => Punct::Dot,
    };
    match b {
        b'{' | b'}' | b'(' | b')' | b'[' | b']' | b';' | b',' | b':' | b'~' => Ok((single, 1)),
        b'.' => {
            if next == Some(b'.') && second == Some(b'.') {
                Ok((Punct::Ellipsis, 3))
            } else {
                Ok((Punct::Dot, 1))
            }
        }
        b'=' => match (next, second) {
            (Some(b'='), Some(b'=')) => Ok((Punct::EqEqEq, 3)),
            (Some(b'='), _) => Ok((Punct::EqEq, 2)),
            (Some(b'>'), _) => Ok((Punct::Arrow, 2)),
            _ => Ok((Punct::Assign, 1)),
        },
        b'!' => match (next, second) {
            (Some(b'='), Some(b'=')) => Ok((Punct::NeqEq, 3)),
            (Some(b'='), _) => Ok((Punct::Neq, 2)),
            _ => Ok((Punct::Not, 1)),
        },
        b'+' => match next {
            Some(b'+') => Ok((Punct::PlusPlus, 2)),
            Some(b'=') => Ok((Punct::PlusAssign, 2)),
            _ => Ok((Punct::Plus, 1)),
        },
        b'-' => match next {
            Some(b'-') => Ok((Punct::MinusMinus, 2)),
            Some(b'=') => Ok((Punct::MinusAssign, 2)),
            _ => Ok((Punct::Minus, 1)),
        },
        b'*' => match (next, second) {
            (Some(b'*'), Some(b'=')) => Ok((Punct::StarStarAssign, 3)),
            (Some(b'*'), _) => Ok((Punct::StarStar, 2)),
            (Some(b'='), _) => Ok((Punct::StarAssign, 2)),
            _ => Ok((Punct::Star, 1)),
        },
        b'/' => Ok(if next == Some(b'=') {
            (Punct::SlashAssign, 2)
        } else {
            (Punct::Slash, 1)
        }),
        b'%' => Ok(if next == Some(b'=') {
            (Punct::PercentAssign, 2)
        } else {
            (Punct::Percent, 1)
        }),
        b'<' => match (next, second) {
            (Some(b'<'), Some(b'=')) => Ok((Punct::ShlAssign, 3)),
            (Some(b'<'), _) => Ok((Punct::Shl, 2)),
            (Some(b'='), _) => Ok((Punct::Le, 2)),
            _ => Ok((Punct::Lt, 1)),
        },
        b'>' => match (next, second, third) {
            (Some(b'>'), Some(b'>'), Some(b'=')) => Ok((Punct::UshrAssign, 4)),
            (Some(b'>'), Some(b'>'), _) => Ok((Punct::Ushr, 3)),
            (Some(b'>'), Some(b'='), _) => Ok((Punct::ShrAssign, 3)),
            (Some(b'>'), _, _) => Ok((Punct::Shr, 2)),
            (Some(b'='), _, _) => Ok((Punct::Ge, 2)),
            _ => Ok((Punct::Gt, 1)),
        },
        b'&' => match (next, second) {
            (Some(b'&'), Some(b'=')) => Ok((Punct::AndAndAssign, 3)),
            (Some(b'&'), _) => Ok((Punct::AndAnd, 2)),
            (Some(b'='), _) => Ok((Punct::BitAndAssign, 2)),
            _ => Ok((Punct::BitAnd, 1)),
        },
        b'|' => match (next, second) {
            (Some(b'|'), Some(b'=')) => Ok((Punct::OrOrAssign, 3)),
            (Some(b'|'), _) => Ok((Punct::OrOr, 2)),
            (Some(b'='), _) => Ok((Punct::BitOrAssign, 2)),
            _ => Ok((Punct::BitOr, 1)),
        },
        b'^' => Ok(if next == Some(b'=') {
            (Punct::BitXorAssign, 2)
        } else {
            (Punct::BitXor, 1)
        }),
        b'?' => match (next, second) {
            (Some(b'?'), Some(b'=')) => Ok((Punct::NullishAssign, 3)),
            (Some(b'?'), _) => Ok((Punct::QuestionQuestion, 2)),
            (Some(b'.'), Some(c)) if !c.is_ascii_digit() => Ok((Punct::QuestionDot, 2)),
            _ => Ok((Punct::Question, 1)),
        },
        _ => Err(JsError::syntax(
            "Invalid or unexpected token",
            Span::new(start as u32, start as u32 + 1),
        )),
    }
}

fn scan_line_comment(bytes: &[u8], start: usize) -> usize {
    let rest = &bytes[start..];
    let split = match memchr2(b'\n', b'\r', rest) {
        Some(idx) => {
            if let Some(ls) = swar::find_ls_ps(&rest[..idx]) {
                ls
            } else {
                idx
            }
        }
        None => swar::find_ls_ps(rest).unwrap_or(rest.len()),
    };
    start + split
}

/// Returns `true` for ECMAScript line terminator characters.
#[inline]
pub(crate) fn is_line_terminator_char(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Returns `true` for ECMAScript white space characters.
#[inline]
pub(crate) fn is_whitespace_char(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\u{000B}' | '\u{000C}' | ' ' | '\u{00A0}' | '\u{FEFF}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}
