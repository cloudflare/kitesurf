// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Byte/UTF-8 ES2025 lexer with SWAR ASCII fast paths and context re-lexing.

mod dispatch;
mod ident;
mod literals;
mod strings;
mod swar;

use dispatch::{OtherOutcome, SIMPLE_PUNCT};
use memchr::{memchr, memchr2};
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::parser::ast::RegExpFlags;

#[optimize(size)]
fn syntax_at(message: &'static str, start: usize, end: usize) -> JsError {
    JsError::syntax(message, Span::new(start as u32, end as u32))
}

const fn trivia_lut() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        table[i] = match b {
            b' ' | b'\t' | 0x0B | 0x0C => 1,
            b'\n' | b'\r' => 3,
            b'/' | b'<' | b'-' | b'#' => 4,
            _ if b >= 0x80 => 4,
            _ => 0,
        };
        i += 1;
    }
    table
}

static TRIVIA_START: [u8; 256] = trivia_lut();

pub(crate) use ident::decode_identifier;
pub(crate) use ident::is_ascii_ident_start;
pub(crate) use strings::{decode_string, decode_template_quasi};
pub(crate) use scan_exports::{swar_prescan_skip, swar_string_stop_len};

/// Flat one-byte token kind shared by keywords, punctuators, and literals.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TokenKind {
    LBrace = 0,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Semicolon,
    Comma,
    Colon,
    Tilde,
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
    QuestionQuestion,
    OrOr,
    AndAnd,
    BitOr,
    BitXor,
    BitAnd,
    EqEq,
    Neq,
    EqEqEq,
    NeqEq,
    Lt,
    Le,
    Gt,
    Ge,
    Shl,
    Shr,
    Ushr,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    StarStar,
    Dot,
    Ellipsis,
    Not,
    Question,
    QuestionDot,
    Arrow,
    Assign,
    PlusPlus,
    MinusMinus,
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
    Ident,
    IdentEsc,
    PrivateIdent,
    PrivateIdentEsc,
    Number,
    NumberLegacyOctal,
    BigInt,
    String,
    TemplateNoSub,
    TemplateHead,
    TemplateMiddle,
    TemplateTail,
    RegExp,
    Eof,
}

pub type Punct = TokenKind;
pub type Kw = TokenKind;

impl TokenKind {
    #[inline(always)]
    pub(crate) fn is_keyword(self) -> bool {
        (self as u8).wrapping_sub(Self::Break as u8) <= (Self::With as u8 - Self::Break as u8)
    }

    #[inline(always)]
    pub(crate) fn is_ident(self) -> bool {
        matches!(self, Self::Ident | Self::IdentEsc)
    }

    #[inline(always)]
    pub(crate) fn is_ident_or_keyword(self) -> bool {
        (self as u8).wrapping_sub(Self::Break as u8) <= (Self::IdentEsc as u8 - Self::Break as u8)
    }

    #[inline(always)]
    pub(crate) fn is_compound_assign(self) -> bool {
        (self as u8).wrapping_sub(Self::PlusAssign as u8)
            <= (Self::NullishAssign as u8 - Self::PlusAssign as u8)
    }

    #[inline(always)]
    pub(crate) fn is_binary_op(self, allow_in: bool) -> bool {
        (self as u8).wrapping_sub(Self::QuestionQuestion as u8)
            <= (Self::StarStar as u8 - Self::QuestionQuestion as u8)
            || self == Self::Instanceof
            || (allow_in && self == Self::In)
    }
}

/// Token with source span and automatic-semicolon-insertion flag.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub span: Span,
    pub kind: TokenKind,
    pub line_terminator_before: bool,
}

/// Saved lexer position for parser checkpointing and lookahead.
#[derive(Clone, Copy, Debug)]
pub struct LexerState {
    pub(crate) pos: u32,
    pub(crate) number_value: f64,
}

#[inline]
pub(super) fn find_block_comment_end(body: &[u8]) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(rel) = memchr(b'*', &body[offset..]) {
        let star = offset + rel;
        if body.get(star + 1) == Some(&b'/') {
            return Some(star);
        }
        offset = star + 1;
    }
    None
}

/// Zero-copy byte lexer over a UTF-8 source buffer.
pub struct Lexer<'a> {
    pub(crate) source: &'a str,
    pub(crate) pos: u32,
    pub(crate) number_value: f64,
    pub(super) trivia_line_term: bool,
    forbid_html_comments: bool,
    /// Start of the first thing that is not first-line trivia, once a `-->` has searched for it.
    first_line_trivia_end: core::cell::Cell<usize>,
}

impl<'a> Lexer<'a> {
    /// Creates a lexer positioned at the start of `source`.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            pos: 0,
            number_value: 0.0,
            trivia_line_term: false,
            forbid_html_comments: false,
            first_line_trivia_end: core::cell::Cell::new(usize::MAX),
        }
    }

    /// Creates a module lexer: Annex B HTML-like comments are SyntaxErrors, not comments.
    pub fn new_module(source: &'a str) -> Self {
        Self {
            forbid_html_comments: true,
            ..Self::new(source)
        }
    }

    #[inline(always)]
    pub(crate) fn bytes(&self) -> &'a [u8] {
        self.source.as_bytes()
    }

    /// Captures the current position.
    #[inline]
    pub fn state(&self) -> LexerState {
        LexerState {
            pos: self.pos,
            number_value: self.number_value,
        }
    }

    /// Restores a previously captured position.
    #[inline]
    pub fn restore(&mut self, state: LexerState) {
        self.pos = state.pos;
        self.number_value = state.number_value;
    }

    #[inline]
    pub(crate) fn seek(&mut self, pos: u32) {
        self.pos = pos;
    }

    /// Lexes the next token into `out`, skipping whitespace and comments first.
    pub(crate) fn next_token_into(&mut self, out: &mut Token) -> Result<(), JsError> {
        let bytes = self.bytes();
        let len = bytes.len();
        let mut pos = self.pos as usize;
        let mut line_terminator_before = false;
        loop {
            if pos >= len {
                self.pos = len as u32;
                out.span = Span::new(self.pos, self.pos);
                out.kind = TokenKind::Eof;
                out.line_terminator_before = line_terminator_before;
                return Ok(());
            }
            let start = pos;
            let b = bytes[start];
            if b <= b' ' {
                if b == b' ' {
                    pos += 1;
                    continue;
                }
                if b == b'\n' {
                    line_terminator_before = true;
                    pos += 1;
                    continue;
                }
                if b == b'\t' || b == 0x0B || b == 0x0C {
                    pos += 1;
                    continue;
                }
                if b == b'\r' {
                    line_terminator_before = true;
                    pos += if bytes.get(pos + 1) == Some(&b'\n') {
                        2
                    } else {
                        1
                    };
                    continue;
                }
                return self.lex_token_slow_into(start, line_terminator_before, out);
            }
            let kind = if ident::is_ascii_ident_start(b) {
                let (end, slow) = scan_ascii_ident_end(bytes, start);
                if slow {
                    return self.lex_token_slow_into(start, line_terminator_before, out);
                }
                pos = end;
                ident::ident_or_keyword_checked(bytes, start, end, b)
            } else if let Some(p) = SIMPLE_PUNCT[b as usize] {
                pos = start + 1;
                p
            } else if b == b'.' {
                match bytes.get(start + 1) {
                    Some(b'0'..=b'9') => {
                        return self.lex_token_slow_into(start, line_terminator_before, out);
                    }
                    Some(b'.') if bytes.get(start + 2) == Some(&b'.') => {
                        pos = start + 3;
                        Punct::Ellipsis
                    }
                    _ => {
                        pos = start + 1;
                        Punct::Dot
                    }
                }
            } else if b == b'=' {
                match bytes.get(start + 1) {
                    Some(b'=') if bytes.get(start + 2) == Some(&b'=') => {
                        pos = start + 3;
                        Punct::EqEqEq
                    }
                    Some(b'=') => {
                        pos = start + 2;
                        Punct::EqEq
                    }
                    Some(b'>') => {
                        pos = start + 2;
                        Punct::Arrow
                    }
                    _ => {
                        pos = start + 1;
                        Punct::Assign
                    }
                }
            } else if b.is_ascii_digit() {
                let simple = match bytes.get(start + 1) {
                    None => true,
                    Some(&n) => {
                        n < 0x80 && !ident::IDENT_CONT[n as usize] && n != b'.' && n != b'\\'
                    }
                };
                if !simple {
                    return self.lex_token_slow_into(start, line_terminator_before, out);
                }
                self.number_value = f64::from(b - b'0');
                pos = start + 1;
                TokenKind::Number
            } else {
                match self.lex_other_byte(bytes, start, b, line_terminator_before, out)? {
                    OtherOutcome::Token(kind, next) => {
                        pos = next;
                        kind
                    }
                    OtherOutcome::Trivia => {
                        line_terminator_before = self.trivia_line_term;
                        pos = self.pos as usize;
                        continue;
                    }
                    OtherOutcome::Written => return Ok(()),
                }
            };
            self.pos = pos as u32;
            *out = Token {
                span: Span::new(start as u32, pos as u32),
                kind,
                line_terminator_before,
            };
            return Ok(());
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn lex_token_slow_into(
        &mut self,
        start: usize,
        line_terminator_before: bool,
        out: &mut Token,
    ) -> Result<(), JsError> {
        self.pos = start as u32;
        let b = self.bytes()[start];
        let kind = match b {
            b'"' | b'\'' => strings::lex_string(self, start)?,
            b'`' => strings::lex_template_start(self, start)?,
            b'0'..=b'9' => literals::lex_number(self, start)?,
            b'.' if self.bytes().get(start + 1).is_some_and(u8::is_ascii_digit) => {
                literals::lex_number(self, start)?
            }
            b if b == b'#' || b == b'\\' || ident::is_ascii_ident_start(b) => {
                let (end, kind) = ident::lex_ident(start, self.source, self.bytes(), b == b'#')?;
                self.pos = end as u32;
                kind
            }
            b if b >= 0x80 => {
                let ch = self.source[start..].chars().next().unwrap_or('\0');
                if ident::is_ident_start_char(ch) {
                    let (end, kind) = ident::lex_ident(start, self.source, self.bytes(), false)?;
                    self.pos = end as u32;
                    kind
                } else {
                    self.pos = (start + ch.len_utf8()) as u32;
                    return Err(syntax_at(
                        "Invalid or unexpected token",
                        start,
                        self.pos as usize,
                    ));
                }
            }
            _ => return Err(syntax_at("Invalid or unexpected token", start, start + 1)),
        };
        let end = self.pos;
        let span = match kind {
            TokenKind::TemplateNoSub => Span::new(start as u32 + 1, end.saturating_sub(1)),
            TokenKind::TemplateHead => Span::new(start as u32 + 1, end.saturating_sub(2)),
            _ => Span::new(start as u32, end),
        };
        out.span = span;
        out.kind = kind;
        out.line_terminator_before = line_terminator_before;
        Ok(())
    }

    #[inline(never)]
    pub(super) fn lex_punct_slow_into(
        &mut self,
        start: usize,
        base: Punct,
        line_terminator_before: bool,
        out: &mut Token,
    ) {
        let bytes = self.bytes();
        let b = bytes[start];
        let (punct, consumed) = if let Some(&next) = bytes.get(start + 1) {
            match (b, next) {
                (b'.', b'.') if bytes.get(start + 2) == Some(&b'.') => (Punct::Ellipsis, 3),
                (b'=', b'=') => third_eq(bytes, start, Punct::EqEq, Punct::EqEqEq),
                (b'=', b'>') => (Punct::Arrow, 2),
                (b'!', b'=') => third_eq(bytes, start, Punct::Neq, Punct::NeqEq),
                (b'+', b'+') => (Punct::PlusPlus, 2),
                (b'+', b'=') => (Punct::PlusAssign, 2),
                (b'-', b'-') => (Punct::MinusMinus, 2),
                (b'-', b'=') => (Punct::MinusAssign, 2),
                (b'*', b'*') => third_eq(bytes, start, Punct::StarStar, Punct::StarStarAssign),
                (b'*', b'=') => (Punct::StarAssign, 2),
                (b'/', b'=') => (Punct::SlashAssign, 2),
                (b'%', b'=') => (Punct::PercentAssign, 2),
                (b'<', b'<') => third_eq(bytes, start, Punct::Shl, Punct::ShlAssign),
                (b'<', b'=') => (Punct::Le, 2),
                (b'>', b'>') => match bytes.get(start + 2).copied() {
                    Some(b'>') if bytes.get(start + 3) == Some(&b'=') => (Punct::UshrAssign, 4),
                    Some(b'>') => (Punct::Ushr, 3),
                    Some(b'=') => (Punct::ShrAssign, 3),
                    _ => (Punct::Shr, 2),
                },
                (b'>', b'=') => (Punct::Ge, 2),
                (b'&', b'&') => third_eq(bytes, start, Punct::AndAnd, Punct::AndAndAssign),
                (b'&', b'=') => (Punct::BitAndAssign, 2),
                (b'|', b'|') => third_eq(bytes, start, Punct::OrOr, Punct::OrOrAssign),
                (b'|', b'=') => (Punct::BitOrAssign, 2),
                (b'^', b'=') => (Punct::BitXorAssign, 2),
                (b'?', b'?') => {
                    third_eq(bytes, start, Punct::QuestionQuestion, Punct::NullishAssign)
                }
                (b'?', b'.') if !bytes.get(start + 2).is_some_and(u8::is_ascii_digit) => {
                    (Punct::QuestionDot, 2)
                }
                _ => (base, 1),
            }
        } else {
            (base, 1)
        };
        let end = (start + consumed) as u32;
        self.pos = end;
        out.span = Span::new(start as u32, end);
        out.kind = punct;
        out.line_terminator_before = line_terminator_before;
    }

    /// Lexes the next token, skipping whitespace and comments first.
    pub fn next_token(&mut self) -> Result<Token, JsError> {
        let mut token = Token {
            kind: TokenKind::Eof,
            span: Span::default(),
            line_terminator_before: false,
        };
        self.next_token_into(&mut token)?;
        Ok(token)
    }

    #[inline]
    fn starts_comment_or_unicode(&self, pos: usize, b: u8, had_line_term: bool) -> bool {
        let bytes = self.bytes();
        match b {
            b'/' => matches!(bytes.get(pos + 1), Some(b'/') | Some(b'*')),
            b'<' => bytes.get(pos..pos + 4) == Some(b"<!--"),
            b'-' => {
                bytes.get(pos..pos + 3) == Some(b"-->")
                    && (had_line_term || self.first_line_trivia_only(pos))
            }
            b'#' => pos == 0 && bytes.get(pos + 1) == Some(&b'!'),
            _ => b >= 0x80,
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn skip_trivia_slow_from(
        &mut self,
        start: usize,
        mut had_line_term: bool,
    ) -> Result<(), JsError> {
        let bytes = self.bytes();
        let len = bytes.len();
        let mut pos = start;
        loop {
            while pos < len {
                let f = TRIVIA_START[bytes[pos] as usize];
                if f == 1 {
                    pos += 1;
                } else if f == 3 {
                    had_line_term = true;
                    if bytes[pos] == b'\r' && bytes.get(pos + 1) == Some(&b'\n') {
                        pos += 2;
                    } else {
                        pos += 1;
                    }
                } else {
                    break;
                }
            }
            let Some(&b) = bytes.get(pos) else {
                break;
            };
            match b {
                b'/' if bytes.get(pos + 1) == Some(&b'/') => {
                    pos = scan_line_comment(bytes, pos + 2);
                }
                b'/' if bytes.get(pos + 1) == Some(&b'*') => {
                    let body = &bytes[pos + 2..];
                    let Some(rel) = find_block_comment_end(body) else {
                        return Err(syntax_at("Unterminated comment", pos, len));
                    };
                    if swar::has_line_terminator(&body[..rel]) {
                        had_line_term = true;
                    }
                    pos += 2 + rel + 2;
                }
                b'<' | b'-' if self.starts_comment_or_unicode(pos, b, had_line_term) => {
                    let width = if b == b'<' { 4 } else { 3 };
                    if self.forbid_html_comments {
                        return Err(syntax_at(
                            "HTML-like comments are not allowed in module code",
                            pos,
                            pos + width,
                        ));
                    }
                    if !cfg!(feature = "annex-b") {
                        break;
                    }
                    pos = scan_line_comment(bytes, pos + width);
                }
                b'#' if pos == 0 && bytes.get(pos + 1) == Some(&b'!') => {
                    pos = scan_line_comment(bytes, pos + 2);
                    had_line_term = false;
                }
                _ if b >= 0x80 => {
                    let Some(ch) = self.source[pos..].chars().next() else {
                        break;
                    };
                    if is_line_terminator_char(ch) {
                        had_line_term = true;
                    } else if !is_whitespace_char(ch) {
                        break;
                    }
                    pos += ch.len_utf8();
                }
                _ => break,
            }
        }
        self.pos = pos as u32;
        self.trivia_line_term = had_line_term;
        Ok(())
    }

    /// True when `source[..end]` holds only whitespace and line-free block comments. The answer
    /// is false for every later `end` once it is false, so repeated calls stay linear.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn first_line_trivia_only(&self, end: usize) -> bool {
        if end > self.first_line_trivia_end.get() {
            return false;
        }
        let bytes = &self.bytes()[..end];
        let mut pos = 0usize;
        while pos < end {
            let b = bytes[pos];
            if TRIVIA_START[b as usize] == 1 {
                pos += 1;
                continue;
            }
            if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
                let body = &bytes[pos + 2..];
                if let Some(rel) = find_block_comment_end(body)
                    && !swar::has_line_terminator(&body[..rel])
                {
                    pos += rel + 4;
                    continue;
                }
            } else if b >= 0x80
                && let Some(ch) = self.source[pos..].chars().next()
                && is_whitespace_char(ch)
            {
                pos += ch.len_utf8();
                continue;
            }
            self.first_line_trivia_end.set(pos);
            return false;
        }
        true
    }

    /// Re-lexes a RegExp literal starting at the current position (a `/`).
    #[optimize(size)]
    pub fn lex_regexp(&mut self) -> Result<(Token, RegExpFlags, u32), JsError> {
        let start = self.pos as usize;
        let (token, flags, pattern_end) = literals::lex_regexp(self)?;
        let pattern = &self.source[start + 1..pattern_end as usize];
        crate::builtins::regexp_cache::validate_literal(pattern, flags).map_err(|error| {
            let (kind, message, _, _) = error.into_parts();
            JsError::new(kind, message).with_span(token.span)
        })?;
        Ok((token, flags, pattern_end))
    }

    /// Scans a template continuation after a `}` at `after_brace`.
    #[optimize(size)]
    pub fn lex_template_continuation(&mut self, after_brace: usize) -> Result<Token, JsError> {
        self.pos = after_brace as u32;
        strings::lex_template_continue(self, after_brace)
    }
}

#[inline]
fn third_eq(bytes: &[u8], start: usize, op: Punct, assign: Punct) -> (Punct, usize) {
    if bytes.get(start + 2) == Some(&b'=') {
        (assign, 3)
    } else {
        (op, 2)
    }
}

fn scan_line_comment(bytes: &[u8], start: usize) -> usize {
    let rest = &bytes[start..];
    let line_end = memchr2(b'\n', b'\r', rest).unwrap_or(rest.len());
    start + swar::find_ls_ps(&rest[..line_end]).unwrap_or(line_end)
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

// Declared after non-test items so wasm32 panic locations in this file keep
// their exact line numbers and the compiled .wasm stays byte-for-byte equal.
#[cfg(target_arch = "x86_64")]
mod simd_x86;

#[cfg(not(target_arch = "x86_64"))]
use ident::scan_ascii_ident_end;
#[cfg(target_arch = "x86_64")]
use simd_x86::scan_ascii_ident_end;

#[cfg(not(target_arch = "x86_64"))]
use swar::ascii_ident_continue_len;
#[cfg(target_arch = "x86_64")]
use simd_x86::ascii_ident_continue_len;

#[cfg(not(target_arch = "x86_64"))]
use swar as scan_exports;
#[cfg(target_arch = "x86_64")]
use simd_x86 as scan_exports;

#[cfg(test)]
mod tests {
    use super::{Lexer, TokenKind};
    use crate::atom::AtomTable;
    use crate::parser::parse_script;

    fn parses(source: &str) -> bool {
        parse_script(source, &mut AtomTable::new(), false).is_ok()
    }

    #[test]
    fn html_close_comment_on_first_line_after_leading_trivia() {
        assert!(parses("   --> hidden\n1"));
        assert!(parses("/*a*/ /*b*/--> hidden\n1"));
        assert!(!parses(";--> not a comment"));
        assert!(!parses("x=1; /*a*/--> not a comment"));
    }

    #[test]
    fn mid_line_html_close_lexes_linearly_after_long_trivia() {
        let mut source = " ".repeat(200_000);
        source.push_str("a-->0;");
        let mut lexer = Lexer::new(&source);
        let ident = lexer.next_token().expect("ident");
        assert_eq!(ident.kind, TokenKind::Ident);
        assert_eq!(ident.span.start as usize, 200_000);
        assert_eq!(
            lexer.next_token().expect("minus").kind,
            TokenKind::MinusMinus
        );
        assert_eq!(lexer.next_token().expect("gt").kind, TokenKind::Gt);
        assert_eq!(lexer.next_token().expect("num").kind, TokenKind::Number);
        let repeat_source = "a-->0;".repeat(20_000);
        let mut repeats = Lexer::new(&repeat_source);
        let mut minus_minus = 0usize;
        loop {
            let token = repeats.next_token().expect("repeat token");
            if token.kind == TokenKind::Eof {
                break;
            }
            if token.kind == TokenKind::MinusMinus {
                minus_minus += 1;
            }
        }
        assert_eq!(minus_minus, 20_000);
    }

    #[test]
    fn hashbang_requires_source_start() {
        let mut lexer = Lexer::new("#! comment\n1");
        let token = lexer.next_token().expect("hashbang at offset zero");
        assert_eq!(token.kind, TokenKind::Number);
        assert_eq!(lexer.number_value, 1.0);
        assert!(!parses("\u{FEFF}#! comment\n1"));
        assert!(!parses(" #! comment\n1"));
    }

    #[test]
    fn strings_allow_unicode_line_separators() {
        for source in [
            "\"a\u{2028}b\"",
            "'abcdefghijklmnopqrstuvwxyz0123456789\u{2028}\u{2029}'",
        ] {
            let mut lexer = Lexer::new(source);
            let token = lexer.next_token().expect("string should lex");
            assert_eq!(token.kind, TokenKind::String);
        }
        assert!(!parses("\"a\nb\""));
    }
    #[test]
    fn block_comments_and_inline_punctuation_lex_cleanly() {
        let source = "(function() { \
            /*a*//* * b **//**/ \
            let a = 1, b = 2; \
            let r1 = a?.5:9; \
            let r2 = .5 + 1.5; \
            let r3 = (a == 1 && b === 2 && a != 2 && b !== 1 && a <= 1 && b >= 2); \
            a += 3; a++; \
            return [r1, r2, r3, a].join(','); \
        })()";
        assert_eq!(crate::eval_fresh(source).expect("lex"), "0.5,2,true,5");
        assert!(!parses("/* unterminated *"));
    }

    #[test]
    fn number_value_survives_peek_and_checkpoint() {
        let mut lexer = Lexer::new("1.5 2.5");
        let first = lexer.next_token().expect("first number");
        assert_eq!(first.kind, TokenKind::Number);
        assert_eq!(lexer.number_value, 1.5);
        let state = lexer.state();
        let second = lexer.next_token().expect("second number");
        assert_eq!(second.kind, TokenKind::Number);
        assert_eq!(lexer.number_value, 2.5);
        lexer.restore(state);
        assert_eq!(lexer.number_value, 1.5);
        assert_eq!(
            crate::eval_fresh(
                "({ 1: 10, 2.5: 20, 0x10: 30, 0b11: 40, 0o10: 50 })[2.5] + (1.5 + 2.5)"
            )
            .expect("numeric keys"),
            "24"
        );
        assert_eq!(
            crate::eval_fresh("let a = (1.25, 2.75); let f = (x = 3.5) => x + a; f()")
                .expect("checkpoint restore"),
            "6.25"
        );
    }

    #[test]
    fn keywords_and_ident_boundary_cases() {
        let keywords = [
            "break",
            "case",
            "catch",
            "class",
            "const",
            "continue",
            "debugger",
            "default",
            "delete",
            "do",
            "else",
            "enum",
            "export",
            "extends",
            "false",
            "finally",
            "for",
            "function",
            "if",
            "import",
            "in",
            "instanceof",
            "new",
            "null",
            "return",
            "super",
            "switch",
            "this",
            "throw",
            "true",
            "try",
            "typeof",
            "var",
            "void",
            "while",
            "with",
        ];
        for kw in keywords {
            let token = Lexer::new(kw).next_token().expect(kw);
            assert!(matches!(token.kind, k if k.is_keyword()), "{kw}");
        }
        for ident in [
            "a",
            "ifx",
            "iff",
            "fore",
            "returns",
            "ret",
            "instanceo",
            "instanceofs",
            "a1_$Z",
        ] {
            let token = Lexer::new(ident).next_token().expect(ident);
            assert_eq!(token.kind, TokenKind::Ident, "{ident}");
        }
        assert_eq!(
            crate::eval_fresh("var \\u0061 = 7; \\u0061").expect("escape ident"),
            "7"
        );
        assert_eq!(
            crate::eval_fresh("var café = 9; café").expect("unicode ident"),
            "9"
        );
        assert_eq!(
            crate::eval_fresh("let r = /a\\/b/gi; r.test('A/B') + ',' + r.flags").expect("regexp"),
            "true,gi"
        );
        assert_eq!(
            crate::eval_fresh("let x = 3, y = 0; while (x-->0) y++; y").expect("mid-line -->"),
            "3"
        );
    }
}
